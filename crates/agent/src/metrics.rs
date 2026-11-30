//! Metriques du noeud, mesurees toutes les 10 s (`INTERVAL`).
//!
//! Elles ne passent pas par la file des messages vers le plan de controle :
//! chaque mesure remplace la precedente dans un emplacement « derniere
//! valeur » (`tokio::sync::watch`). Le lien (voir `transport`) envoie la
//! derniere mesure une fois juste apres `State` a chaque (re)connexion, puis
//! chaque nouvelle mesure tant qu'il est connecte. Hors connexion rien ne
//! s'accumule : apres une longue coupure, une seule mesure part. Une mesure
//! peut donc etre perdue ou, rarement, renvoyee : seule la plus recente
//! compte.
//!
//! Chaque mesure porte aussi le conteneur servi de chaque service (etat
//! local) : CPU et memoire s'il tourne, `running: false` s'il est arrete,
//! en echec ou disparu (y compris hors du panneau). Pour un projet Compose,
//! elle porte aussi ses autres conteneurs (`components` : base de donnees,
//! cache...), lus en une seule liste Docker et mesures `PARALLEL` a la fois,
//! `MAX_COMPONENTS` au plus : la consommation reelle d'un projet apres une
//! charge se voit service par service.
//!
//! Periode de 10 s (30 s avant la v0.1.2) : le panneau affiche ces mesures
//! en direct. Le plan de controle n'en enregistre qu'une par
//! `metrics::STORE_EVERY` (30 s) en base ; les autres ne servent qu'au
//! direct. Cout pour l'agent : une lecture `/proc` et un appel
//! `/containers/{id}/stats` par conteneur mesure toutes les 10 s.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use proto::{ComponentMetrics, ContainerMetrics, NodeMetrics};
use shared::ids::{DeploymentId, ServiceId};
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior};

use crate::deploy::compose::COMPOSE_SERVICE_LABEL;
use crate::docker::{COMPOSE_LABEL, ContainerId, DockerOps, PROJECT_LABEL, ROLE_LABEL};
use crate::state::{DeploymentRecord, StateDb};

/// Periode de collecte (mesures affichees en direct par le panneau).
pub const INTERVAL: Duration = Duration::from_secs(10);
/// Autres conteneurs Compose mesures au plus par mesure.
pub const MAX_COMPONENTS: usize = 64;
/// Lectures de consommation simultanees des autres conteneurs Compose.
const PARALLEL: usize = 4;
/// Delai maximal de chaque appel a Docker pendant une mesure : un Docker qui
/// ne repond plus ne bloque pas la boucle de mesure.
pub const DOCKER_TIMEOUT: Duration = Duration::from_secs(10);

/// Emplacement de la derniere mesure (`None` avant la premiere).
pub type Slot = watch::Sender<Option<NodeMetrics>>;
/// Lecture de la derniere mesure (donnee au lien, `Agent::with_metrics`).
pub type Latest = watch::Receiver<Option<NodeMetrics>>;

/// Emplacement vide et son lecteur.
pub fn slot() -> (Slot, Latest) {
    watch::channel(None)
}

/// Mesure une fois et remplace la valeur precedente (meme identique : le
/// lien l'envoie).
pub async fn sample_once<D: DockerOps>(docker: &D, db: &StateDb, slot: &Slot) {
    match tokio::time::timeout(DOCKER_TIMEOUT, docker.stats()).await {
        Ok(Ok(mut m)) => {
            let serving = match db.serving() {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!("{e}");
                    Vec::new()
                }
            };
            m.containers = containers(docker, &serving).await;
            m.components = components(docker, &serving).await;
            slot.send_replace(Some(m));
        }
        Ok(Err(e)) => tracing::warn!("metriques indisponibles : {e}"),
        Err(_) => tracing::warn!("metriques indisponibles : Docker ne repond pas"),
    }
}

/// Conteneur servi de chaque service. Sante illisible : conteneur omis
/// (aucune conclusion) ; consommation illisible : zeros.
async fn containers<D: DockerOps>(
    docker: &D,
    serving: &[DeploymentRecord],
) -> Vec<ContainerMetrics> {
    let mut out = Vec::with_capacity(serving.len());
    for record in serving {
        let running =
            match tokio::time::timeout(DOCKER_TIMEOUT, docker.health(&record.container)).await {
                Ok(Ok(h)) => h.is_healthy(),
                Ok(Err(e)) => {
                    tracing::warn!(
                        "deploiement {} : sante illisible ({e})",
                        record.deployment.deployment_id
                    );
                    continue;
                }
                Err(_) => {
                    tracing::warn!(
                        "deploiement {} : sante illisible (Docker ne repond pas)",
                        record.deployment.deployment_id
                    );
                    continue;
                }
            };
        let (cpu_percent, mem_used_bytes) = if running {
            tokio::time::timeout(DOCKER_TIMEOUT, docker.container_usage(&record.container))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .unwrap_or((0.0, 0))
        } else {
            (0.0, 0)
        };
        out.push(ContainerMetrics {
            deployment_id: record.deployment.deployment_id,
            service_id: record.deployment.service_id,
            cpu_percent,
            mem_used_bytes,
            running,
        });
    }
    out
}

/// Autres conteneurs du projet Compose de chaque deploiement servi : meme
/// projet Compose (`COMPOSE_LABEL`) et meme projet Ciphera que le conteneur
/// servi, service Compose nomme, hors conteneurs techniques (`ROLE_LABEL`).
/// Liste illisible : aucun (aucune conclusion) ; consommation illisible ou
/// conteneur arrete : zeros.
async fn components<D: DockerOps>(
    docker: &D,
    serving: &[DeploymentRecord],
) -> Vec<ComponentMetrics> {
    if serving.is_empty() {
        return Vec::new();
    }
    let all = match tokio::time::timeout(DOCKER_TIMEOUT, docker.list_managed(&[])).await {
        Ok(Ok(all)) => all,
        Ok(Err(e)) => {
            tracing::warn!("conteneurs Compose illisibles ({e})");
            return Vec::new();
        }
        Err(_) => {
            tracing::warn!("conteneurs Compose illisibles (Docker ne repond pas)");
            return Vec::new();
        }
    };
    let label = |c: &crate::docker::ManagedContainer, key: &str| {
        c.labels
            .get(key)
            .map(String::as_str)
            .unwrap_or("")
            .to_string()
    };
    let mut found = Vec::new();
    for record in serving {
        // Conteneur servi, retrouve par identifiant ou par nom.
        let Some(served) = all
            .iter()
            .find(|c| c.id == record.container || c.name == record.container.0)
        else {
            continue;
        };
        let compose = label(served, COMPOSE_LABEL);
        let project = label(served, PROJECT_LABEL);
        if compose.is_empty() {
            continue;
        }
        for c in &all {
            let name = label(c, COMPOSE_SERVICE_LABEL);
            if c.id == served.id
                || name.is_empty()
                || label(c, COMPOSE_LABEL) != compose
                || label(c, PROJECT_LABEL) != project
                || !label(c, ROLE_LABEL).is_empty()
            {
                continue;
            }
            found.push(Component {
                deployment_id: record.deployment.deployment_id,
                service_id: record.deployment.service_id,
                container: c.id.clone(),
                name,
                running: !c.stopped,
            });
        }
    }
    found.sort_by(|a, b| {
        (a.deployment_id.to_string(), &a.name).cmp(&(b.deployment_id.to_string(), &b.name))
    });
    found.truncate(MAX_COMPONENTS);
    // Futurs construits avant le flux (aucune fermeture dans son type) : le
    // futur de la boucle de mesure reste `Send` pour `tokio::spawn`.
    let reads: Vec<_> = found.into_iter().map(|c| usage(docker, c)).collect();
    futures_util::stream::iter(reads)
        .buffered(PARALLEL)
        .collect()
        .await
}

/// Service Compose retenu, avant lecture de sa consommation.
struct Component {
    deployment_id: DeploymentId,
    service_id: ServiceId,
    container: ContainerId,
    name: String,
    running: bool,
}

/// Consommation d'un service Compose (arrete ou illisible : zeros). Fonction
/// nommee (et non bloc async dans une fermeture) : le futur reste `Send`
/// pour `tokio::spawn`.
async fn usage<D: DockerOps>(docker: &D, c: Component) -> ComponentMetrics {
    let (cpu_percent, mem_used_bytes) = if c.running {
        tokio::time::timeout(DOCKER_TIMEOUT, docker.container_usage(&c.container))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
            .unwrap_or((0.0, 0))
    } else {
        (0.0, 0)
    };
    ComponentMetrics {
        deployment_id: c.deployment_id,
        service_id: c.service_id,
        name: c.name,
        cpu_percent,
        mem_used_bytes,
        running: c.running,
    }
}

/// Mesure toutes les `INTERVAL` (premiere mesure apres une periode) tant que
/// quelqu'un lit l'emplacement.
pub async fn run<D: DockerOps>(docker: Arc<D>, db: StateDb, slot: Slot) {
    let mut tick = tokio::time::interval_at(Instant::now() + INTERVAL, INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            () = slot.closed() => return,
        }
        sample_once(docker.as_ref(), &db, &slot).await;
    }
}
