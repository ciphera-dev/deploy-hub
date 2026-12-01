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
//! elle porte aussi ses autres services (`components` : base de donnees,
//! cache...), lus en une seule liste Docker, `MAX_COMPONENTS` au plus : la
//! consommation reelle d'un projet apres une charge se voit service par
//! service. Les anciens conteneurs exposes gardes pour le retour arriere
//! (et le nouveau, pendant un deploiement) portent `DEPLOYMENT_LABEL` : ils
//! ne sont pas des services du projet et restent hors de la liste (meme
//! regle que `Deployer::compose_siblings`).
//!
//! Periode de 10 s (30 s avant la v0.1.2) : le panneau affiche ces mesures
//! en direct. Le plan de controle n'en enregistre qu'une par
//! `MIN_INTERVAL` (25 s, soit une sur trois) en base ; les autres ne servent
//! qu'au direct.
//!
//! Cout pour l'agent, toutes les 10 s : une lecture `/proc` du noeud, une
//! liste des conteneurs geres, puis par conteneur mesure un `inspect` (et
//! un appel de sante pour un conteneur servi) et un `stats` sans flux. Pour
//! ce dernier, Docker attend un second echantillon (environ 1 a 2 s) afin
//! de calculer le CPU : les lectures se font donc `PARALLEL` a la fois
//! (conteneurs servis et autres services ensemble) et toute la mesure tient
//! dans `SAMPLE_BUDGET` (8 s). Une lecture qui n'a pas abouti dans ce
//! budget ne donne jamais un faux 0 : conteneur servi omis (aucune
//! conclusion, comme une sante illisible), service Compose sans
//! consommation (`None`, « mesure indisponible »). La mesure part quand
//! meme, la suivante 10 s plus tard ; la file des lectures commence a un
//! rang different a chaque mesure (`ROTATION`) : au-dela de ce que le
//! budget permet de lire, ce ne sont pas toujours les memes conteneurs qui
//! manquent. Avec une dizaine de conteneurs, une mesure prend environ 2 a
//! 4 s.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use proto::{ComponentMetrics, ContainerMetrics, NodeMetrics};
use shared::ids::{DeploymentId, ServiceId};
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior};

use crate::deploy::compose::COMPOSE_SERVICE_LABEL;
use crate::docker::{
    COMPOSE_LABEL, ContainerId, DEPLOYMENT_LABEL, DockerOps, ManagedContainer, PROJECT_LABEL,
    ROLE_LABEL,
};
use crate::state::{DeploymentRecord, StateDb};

/// Periode de collecte (mesures affichees en direct par le panneau).
pub const INTERVAL: Duration = Duration::from_secs(10);
/// Autres conteneurs Compose mesures au plus par mesure.
pub const MAX_COMPONENTS: usize = 64;
/// Lectures Docker simultanees pendant une mesure (conteneurs servis et
/// autres services Compose ensemble).
pub const PARALLEL: usize = 8;
/// Duree maximale d'une mesure (lecture du noeud comprise) : la cadence de
/// `INTERVAL` reste tenue meme avec beaucoup de conteneurs ou un Docker
/// lent.
pub const SAMPLE_BUDGET: Duration = Duration::from_secs(8);
/// Rang de depart de la file des lectures, avance a chaque mesure.
static ROTATION: AtomicUsize = AtomicUsize::new(0);

/// Emplacement de la derniere mesure (`None` avant la premiere).
pub type Slot = watch::Sender<Option<NodeMetrics>>;
/// Lecture de la derniere mesure (donnee au lien, `Agent::with_metrics`).
pub type Latest = watch::Receiver<Option<NodeMetrics>>;

/// Emplacement vide et son lecteur.
pub fn slot() -> (Slot, Latest) {
    watch::channel(None)
}

/// Mesure une fois et remplace la valeur precedente (meme identique : le
/// lien l'envoie). Tient dans `SAMPLE_BUDGET`.
pub async fn sample_once<D: DockerOps>(docker: &D, db: &StateDb, slot: &Slot) {
    let deadline = Instant::now() + SAMPLE_BUDGET;
    match tokio::time::timeout_at(deadline, docker.stats()).await {
        Ok(Ok(mut m)) => {
            let serving = match db.serving() {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!("{e}");
                    Vec::new()
                }
            };
            let listed = if serving.is_empty() {
                Vec::new()
            } else {
                match tokio::time::timeout_at(deadline, docker.list_managed(&[])).await {
                    Ok(Ok(all)) => all,
                    Ok(Err(e)) => {
                        tracing::warn!("conteneurs Compose illisibles ({e})");
                        Vec::new()
                    }
                    Err(_) => {
                        tracing::warn!("conteneurs Compose illisibles (Docker ne repond pas)");
                        Vec::new()
                    }
                }
            };
            let mut reads: Vec<Read> = serving.iter().map(Read::Served).collect();
            reads.extend(
                components(&serving, &listed)
                    .into_iter()
                    .map(Read::Component),
            );
            // Depart tournant (voir l'en-tete), resultats remis dans l'ordre.
            let mut order: Vec<usize> = (0..reads.len()).collect();
            if !order.is_empty() {
                let start = ROTATION.fetch_add(1, Ordering::Relaxed) % order.len();
                order.rotate_left(start);
            }
            let mut slots: Vec<Option<Read>> = reads.into_iter().map(Some).collect();
            // Futurs construits avant le flux (aucune fermeture dans son
            // type) : le futur de la boucle de mesure reste `Send` pour
            // `tokio::spawn`.
            let futures: Vec<_> = order
                .iter()
                .filter_map(|&i| slots[i].take().map(|r| read(docker, i, r, deadline)))
                .collect();
            let mut done: Vec<(usize, Measured)> = futures_util::stream::iter(futures)
                .buffered(PARALLEL)
                .collect()
                .await;
            done.sort_by_key(|(i, _)| *i);
            for (_, measured) in done {
                match measured {
                    Measured::Served(Some(c)) => m.containers.push(c),
                    Measured::Served(None) => {}
                    Measured::Component(c) => m.components.push(c),
                }
            }
            slot.send_replace(Some(m));
        }
        Ok(Err(e)) => tracing::warn!("metriques indisponibles : {e}"),
        Err(_) => tracing::warn!("metriques indisponibles : Docker ne repond pas"),
    }
}

/// Lecture a faire pendant une mesure.
enum Read<'a> {
    Served(&'a DeploymentRecord),
    Component(Component),
}

/// Resultat d'une lecture (conteneur servi omis : sante ou consommation
/// illisible).
enum Measured {
    Served(Option<ContainerMetrics>),
    Component(ComponentMetrics),
}

/// Consommation d'un conteneur en marche, avant `deadline` (illisible ou
/// hors delai : absente).
async fn usage_of<D: DockerOps>(
    docker: &D,
    id: &ContainerId,
    deadline: Instant,
) -> Option<(f32, u64)> {
    tokio::time::timeout_at(deadline, docker.container_usage(id))
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
}

/// Une lecture. Fonction nommee (et non bloc async dans une fermeture) : le
/// futur reste `Send` pour `tokio::spawn`.
async fn read<D: DockerOps>(
    docker: &D,
    rank: usize,
    r: Read<'_>,
    deadline: Instant,
) -> (usize, Measured) {
    let measured = match r {
        Read::Served(record) => Measured::Served(served(docker, record, deadline).await),
        Read::Component(c) => {
            let (cpu_percent, mem_used_bytes) = if c.running {
                match usage_of(docker, &c.container, deadline).await {
                    Some((cpu, mem)) => (Some(cpu), Some(mem)),
                    None => (None, None),
                }
            } else {
                (Some(0.0), Some(0))
            };
            Measured::Component(ComponentMetrics {
                deployment_id: c.deployment_id,
                service_id: c.service_id,
                name: c.name,
                cpu_percent,
                mem_used_bytes,
                running: c.running,
            })
        }
    };
    (rank, measured)
}

/// Conteneur servi d'un service. Sante ou consommation (en marche)
/// illisible ou hors delai : conteneur omis (aucune conclusion, jamais un
/// faux 0).
async fn served<D: DockerOps>(
    docker: &D,
    record: &DeploymentRecord,
    deadline: Instant,
) -> Option<ContainerMetrics> {
    let id = record.deployment.deployment_id;
    let running = match tokio::time::timeout_at(deadline, docker.health(&record.container)).await {
        Ok(Ok(h)) => h.is_healthy(),
        Ok(Err(e)) => {
            tracing::warn!("deploiement {id} : sante illisible ({e})");
            return None;
        }
        Err(_) => {
            tracing::warn!("deploiement {id} : sante illisible (Docker ne repond pas)");
            return None;
        }
    };
    let (cpu_percent, mem_used_bytes) = if running {
        let Some(usage) = usage_of(docker, &record.container, deadline).await else {
            tracing::debug!("deploiement {id} : consommation non lue a temps");
            return None;
        };
        usage
    } else {
        (0.0, 0)
    };
    Some(ContainerMetrics {
        deployment_id: id,
        service_id: record.deployment.service_id,
        cpu_percent,
        mem_used_bytes,
        running,
    })
}

/// Autres services du projet Compose de chaque deploiement servi, parmi
/// `all` : meme projet Compose (`COMPOSE_LABEL`) et meme projet Ciphera que
/// le conteneur servi, service Compose nomme, hors conteneurs techniques
/// (`ROLE_LABEL`) et hors conteneurs exposes d'un deploiement
/// (`DEPLOYMENT_LABEL` : anciens gardes pour le retour arriere, nouveau en
/// cours de deploiement). `MAX_COMPONENTS` au plus.
fn components(serving: &[DeploymentRecord], all: &[ManagedContainer]) -> Vec<Component> {
    let label = |c: &ManagedContainer, key: &str| {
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
        for c in all {
            let name = label(c, COMPOSE_SERVICE_LABEL);
            if c.id == served.id
                || name.is_empty()
                || label(c, COMPOSE_LABEL) != compose
                || label(c, PROJECT_LABEL) != project
                || !label(c, ROLE_LABEL).is_empty()
                || !label(c, DEPLOYMENT_LABEL).is_empty()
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
    found
}

/// Service Compose retenu, avant lecture de sa consommation.
struct Component {
    deployment_id: DeploymentId,
    service_id: ServiceId,
    container: ContainerId,
    name: String,
    running: bool,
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
