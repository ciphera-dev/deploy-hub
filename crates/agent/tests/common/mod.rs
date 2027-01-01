#![allow(dead_code)]
//! `DockerOps` simule : enregistre les conteneurs et reseaux demandes, sante
//! fixee par le test, metriques constantes.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use bollard::models::ContainerCreateBody;
use ciphera_agent::docker::{
    COMPOSE_PROJECT_KEY, ContainerId, ContainerLog, ContainerSnapshot, ContainerSpec,
    DEPLOYMENT_LABEL, DockerError, DockerOps, EndpointOwner, ExecOutput, Health, LogStart,
    MANAGED_LABEL, ManagedContainer, PREPARE_ROLE, PROJECT_LABEL, ROLE_LABEL, SPEC_LABEL,
    SecretFile, compose_project_prefix, is_environment_volume, is_prepare_volume,
    is_project_volume, network_database, network_project,
};
use futures_util::stream::{self, BoxStream, StreamExt};
use proto::NodeMetrics;
use shared::ids::{DeploymentId, EnvironmentId, ProjectId};
use tokio::sync::mpsc;

/// Conteneur connu du faux Docker.
#[derive(Clone, Debug)]
pub struct FakeContainer {
    pub name: String,
    pub image: String,
    pub labels: HashMap<String, String>,
    /// Adresse sur le reseau de projet (`project_address`).
    pub ip: Option<IpAddr>,
    pub running: bool,
}

#[derive(Default)]
pub struct FakeDocker {
    /// Ordre des appels : `network:<nom>`, `run:<nom>` ou `stop:<id>`.
    pub calls: Mutex<Vec<String>>,
    pub runs: Mutex<Vec<ContainerSpec>>,
    /// Sante par identifiant de conteneur (absent : `Missing`).
    pub health: Mutex<HashMap<String, Health>>,
    /// Docker ne repond plus (sante et metriques en attente infinie).
    pub hang: AtomicBool,
    /// `stop` echoue (erreur d'API) tant que vrai.
    pub fail_stop: AtomicBool,
    /// `runs_as_root` echoue (erreur d'API) tant que vrai.
    pub fail_inspect: AtomicBool,
    /// `run` echoue avec cette erreur d'API (refus au demarrage).
    pub fail_run: Mutex<Option<String>>,
    /// Conteneurs existants par identifiant.
    pub containers: Mutex<HashMap<String, FakeContainer>>,
    /// Duree de la suppression des images (nettoyage lent).
    pub rmi_delay: Mutex<std::time::Duration>,
    /// Journaux par conteneur (`feed_logs`) : le flux suit le canal jusqu'a
    /// sa fermeture ; sans canal, flux vide.
    pub log_feeds: Mutex<HashMap<String, mpsc::UnboundedReceiver<ContainerLog>>>,
    /// CPU (%) et memoire (octets) par conteneur (`container_usage`).
    pub usage: Mutex<HashMap<String, (f32, u64)>>,
    /// Duree de chaque lecture de consommation (Docker attend un second
    /// echantillon pour le CPU).
    pub usage_delay: Mutex<std::time::Duration>,
    /// Reseaux existants (crees par `ensure_network` ou `add_network`).
    pub networks: Mutex<HashSet<String>>,
    /// Rattachements explicites (conteneur, reseau) en plus de celui d'un
    /// conteneur a son reseau de projet (etiquette du projet).
    pub attached: Mutex<Vec<(String, String)>>,
    /// Volumes existants : nom -> etiquettes.
    pub volumes: Mutex<HashMap<String, HashMap<String, String>>>,
    /// `remove` et `remove_with_volumes` echouent (erreur d'API) tant que vrai.
    pub fail_remove: AtomicBool,
    /// `remove_project_volumes` et `remove_environment_volumes` echouent
    /// tant que vrai.
    pub fail_volumes: AtomicBool,
    /// `remove_network` echoue tant que vrai.
    pub fail_network: AtomicBool,
    /// Etiquettes d'image presentes (`remove_deployment_images` retire
    /// celles du deploiement).
    pub images: Mutex<Vec<String>>,
    /// `remove_deployment_images` echoue (erreur d'API) tant que vrai.
    pub fail_rmi: AtomicBool,
    /// `recreate` echoue (erreur d'API) tant que vrai.
    pub fail_recreate: AtomicBool,
    /// Duree de `recreate` (restauration lente).
    pub recreate_delay: Mutex<std::time::Duration>,
    /// Duree de `remove` et `remove_with_volumes` (retrait lent).
    pub remove_delay: Mutex<std::time::Duration>,
    /// Suppressions de conteneur en cours, et leur plus grand nombre
    /// simultane.
    pub removing_now: std::sync::atomic::AtomicUsize,
    pub max_removing: std::sync::atomic::AtomicUsize,
    /// Conteneurs crees sans demarrage (`create_container`).
    pub created: Mutex<Vec<ContainerSpec>>,
    /// Depots de fichiers : conteneur, puis (chemin, uid, gid, contenu).
    pub uploads: Mutex<Vec<(String, Vec<UploadedFile>)>>,
    /// Execs : conteneur, compte, argv, entree.
    pub execs: Mutex<Vec<ExecCall>>,
    /// Code de sortie des execs `exec_stdin` (0 par defaut).
    pub exec_exit: Mutex<i64>,
    /// Sortie de `exec_read` par premier argument (`psql`, `du`).
    pub exec_output: Mutex<HashMap<String, Vec<u8>>>,
    /// `pull_image` echoue tant que vrai.
    pub fail_pull: AtomicBool,
    /// Duree de `pull_image` (telechargement lent).
    pub pull_delay: Mutex<std::time::Duration>,
    /// `upload_files` echoue tant que vrai.
    pub fail_upload: AtomicBool,
    /// `network_endpoints` echoue tant que vrai.
    pub fail_endpoints: AtomicBool,
    /// Vrai : un reseau de base verifie (`database_network_exists`)
    /// disparait aussitot apres (base supprimee pendant le deploiement).
    pub vanish_checked_networks: AtomicBool,
    /// Vrai : `run` cree le conteneur puis echoue (demarrage refuse, par
    /// exemple sur un reseau de base disparu) en le laissant en place.
    pub fail_run_after_create: AtomicBool,
    /// Issues des prochains `exec_stdin`, dans l'ordre (vide : `exec_exit`).
    pub exec_script: Mutex<std::collections::VecDeque<Scripted>>,
    /// `restart` echoue (erreur d'API) tant que vrai.
    pub fail_restart: AtomicBool,
    /// Sortie des `exec_read` de `psql` qui lisent leur SQL sur stdin
    /// (entretien du primaire) ; issue prise dans `exec_script` comme un
    /// `exec_stdin` (code non nul : erreur).
    pub sql_output: Mutex<Vec<u8>>,
}

/// Issue imposee d'un `exec_stdin` simule.
#[derive(Clone, Copy, Debug)]
pub enum Scripted {
    Exit(i64),
    /// Delai depasse (`DockerError::ExecTimeout`).
    Timeout,
    /// Erreur d'API (exec coupe).
    Fail,
}

/// Fichier depose dans un conteneur simule.
#[derive(Clone, Debug)]
pub struct UploadedFile {
    pub path: String,
    pub uid: u32,
    pub gid: u32,
    pub content: Vec<u8>,
}

/// Exec simule.
#[derive(Clone, Debug)]
pub struct ExecCall {
    pub container: String,
    pub user: String,
    pub argv: Vec<String>,
    pub stdin: Vec<u8>,
}

impl FakeDocker {
    /// Ajoute un conteneur gere (cree hors de `run` : bac a sable, Compose).
    pub fn add_container(&self, id: &str, name: &str, labels: &[(&str, &str)], ip: Option<&str>) {
        let mut labels: HashMap<String, String> = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        labels.insert(MANAGED_LABEL.to_string(), "true".to_string());
        self.containers.lock().unwrap().insert(
            id.to_string(),
            FakeContainer {
                name: name.to_string(),
                image: String::new(),
                labels,
                ip: ip.map(|ip| ip.parse().unwrap()),
                running: true,
            },
        );
    }

    /// Marque le conteneur `id` en marche ou arrete.
    pub fn set_running(&self, id: &str, running: bool) {
        if let Some(c) = self.containers.lock().unwrap().get_mut(id) {
            c.running = running;
        }
    }

    /// Rattache le conteneur `id` au reseau `network`.
    pub fn attach(&self, id: &str, network: &str) {
        self.attached
            .lock()
            .unwrap()
            .push((id.to_string(), network.to_string()));
    }

    /// Ajoute un reseau existant.
    pub fn add_network(&self, name: &str) {
        self.networks.lock().unwrap().insert(name.to_string());
    }

    /// Ajoute un volume du projet Compose `compose_project` (cle `key`).
    pub fn add_volume(&self, compose_project: &str, key: &str) {
        self.volumes.lock().unwrap().insert(
            format!("{compose_project}_{key}"),
            HashMap::from([(COMPOSE_PROJECT_KEY.to_string(), compose_project.to_string())]),
        );
    }

    /// Volume `name` cree par le projet Compose `created_by` (etiquette de
    /// Compose), par exemple `ciphera-d-<id>` pour un volume monte seulement
    /// par le service expose.
    pub fn add_volume_created_by(&self, name: &str, created_by: &str) {
        self.volumes.lock().unwrap().insert(
            name.to_string(),
            HashMap::from([(COMPOSE_PROJECT_KEY.to_string(), created_by.to_string())]),
        );
    }

    /// Volume de sortie de `railpack prepare` du deploiement `deployment`
    /// (etiquettes posees par le bac a sable). Comme pour Docker, il est
    /// monte tant que le bac a sable de ce deploiement existe.
    pub fn add_prepare_volume(&self, name: &str, deployment: DeploymentId) {
        self.volumes.lock().unwrap().insert(
            name.to_string(),
            HashMap::from([
                (MANAGED_LABEL.to_string(), "true".to_string()),
                (ROLE_LABEL.to_string(), PREPARE_ROLE.to_string()),
                (DEPLOYMENT_LABEL.to_string(), deployment.to_string()),
            ]),
        );
    }

    pub fn has_network(&self, name: &str) -> bool {
        self.networks.lock().unwrap().contains(name)
    }

    pub fn volume_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.volumes.lock().unwrap().keys().cloned().collect();
        names.sort();
        names
    }

    /// Canal des journaux du conteneur `id`, lu par le prochain `logs`.
    pub fn feed_logs(&self, id: &str) -> mpsc::UnboundedSender<ContainerLog> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.log_feeds.lock().unwrap().insert(id.to_string(), rx);
        tx
    }

    pub fn container(&self, id: &str) -> Option<FakeContainer> {
        self.containers.lock().unwrap().get(id).cloned()
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    pub fn set_usage(&self, container: &str, cpu_percent: f32, mem_used_bytes: u64) {
        self.usage
            .lock()
            .unwrap()
            .insert(container.to_string(), (cpu_percent, mem_used_bytes));
    }

    pub fn set_health(&self, container: &str, health: Health) {
        self.health
            .lock()
            .unwrap()
            .insert(container.to_string(), health);
    }

    /// Suppression d'un conteneur, lente si `remove_delay` est donne ;
    /// compte les suppressions simultanees.
    async fn slow_remove(&self) {
        let delay = *self.remove_delay.lock().unwrap();
        if delay.is_zero() {
            return;
        }
        let now = self.removing_now.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_removing.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(delay).await;
        self.removing_now.fetch_sub(1, Ordering::SeqCst);
    }

    async fn maybe_hang(&self) {
        if self.hang.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
    }
}

pub fn metrics() -> NodeMetrics {
    NodeMetrics {
        cpu_percent: 12.5,
        mem_used_bytes: 1 << 30,
        mem_total_bytes: 4 << 30,
        disk_used_bytes: 10 << 30,
        disk_total_bytes: 40 << 30,
        net_rx_bytes: 1000,
        net_tx_bytes: 2000,
        containers: Vec::new(),
        components: Vec::new(),
    }
}

impl DockerOps for FakeDocker {
    async fn run(&self, spec: &ContainerSpec) -> Result<ContainerId, DockerError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("run:{}", spec.name()));
        self.runs.lock().unwrap().push(spec.clone());
        if let Some(e) = self.fail_run.lock().unwrap().clone() {
            return Err(DockerError::Api(e));
        }
        let id = format!("id-{}", spec.name());
        // Reseaux des bases branches avant le demarrage ; absent : refus de
        // Docker (404), aucun conteneur.
        for net in spec.extra_networks() {
            if !self.networks.lock().unwrap().contains(net) {
                return Err(DockerError::Api(format!("reseau {net} absent")));
            }
        }
        for net in spec.extra_networks() {
            self.calls
                .lock()
                .unwrap()
                .push(format!("connect:{net}:{}", spec.name()));
            self.attached
                .lock()
                .unwrap()
                .push((id.clone(), net.clone()));
        }
        let mut containers = self.containers.lock().unwrap();
        let n = containers.len() + 10;
        let mut labels: HashMap<String, String> = spec.labels().iter().cloned().collect();
        labels.insert(MANAGED_LABEL.to_string(), "true".to_string());
        containers.insert(
            id.clone(),
            FakeContainer {
                name: spec.name().to_string(),
                image: spec.image().to_string(),
                labels,
                ip: Some(format!("172.18.0.{n}").parse().unwrap()),
                running: true,
            },
        );
        if self.fail_run_after_create.load(Ordering::SeqCst) {
            if let Some(c) = containers.get_mut(&id) {
                c.running = false;
            }
            return Err(DockerError::Api("demarrage refuse".into()));
        }
        Ok(ContainerId(id))
    }

    async fn stop(&self, id: &ContainerId) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("stop:{}", id.0));
        if self.fail_stop.load(Ordering::SeqCst) {
            return Err(DockerError::Api("arret refuse".into()));
        }
        if let Some(c) = self.containers.lock().unwrap().get_mut(&id.0) {
            c.running = false;
            // Comme Docker : un conteneur arrete n'a plus d'adresse.
            c.ip = None;
        }
        Ok(())
    }

    async fn restart(&self, id: &ContainerId) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("restart:{}", id.0));
        if self.fail_restart.load(Ordering::SeqCst) {
            return Err(DockerError::Api("redemarrage refuse".into()));
        }
        if let Some(c) = self.containers.lock().unwrap().get_mut(&id.0) {
            c.running = true;
            // Docker peut attribuer une autre adresse au redemarrage.
            match c.ip {
                Some(IpAddr::V4(ip)) => {
                    let [a, b, _, d] = ip.octets();
                    c.ip = Some(IpAddr::V4(std::net::Ipv4Addr::new(a, b, 1, d)));
                }
                Some(IpAddr::V6(_)) => {}
                None => c.ip = Some(IpAddr::V4(std::net::Ipv4Addr::new(172, 18, 2, 1))),
            }
        }
        Ok(())
    }

    async fn runs_as_root(&self, id: &ContainerId) -> Result<bool, DockerError> {
        // Utilisateur demande a la creation ; absent : celui de l'image (root).
        if self.fail_inspect.load(Ordering::SeqCst) {
            return Err(DockerError::Api("inspect refuse".into()));
        }
        // Conteneur inconnu du faux : non.
        let runs = self.runs.lock().unwrap();
        Ok(runs
            .iter()
            .rev()
            .find(|s| format!("id-{}", s.name()) == id.0)
            .is_some_and(|s| ciphera_agent::docker::user_is_root(s.user())))
    }

    async fn health(&self, id: &ContainerId) -> Result<Health, DockerError> {
        self.maybe_hang().await;
        Ok(self
            .health
            .lock()
            .unwrap()
            .get(&id.0)
            .copied()
            .unwrap_or(Health::Missing))
    }

    async fn logs(
        &self,
        id: &ContainerId,
        start: LogStart,
        follow: bool,
    ) -> BoxStream<'static, ContainerLog> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("logs:{}:{start}:{follow}", id.0));
        match self.log_feeds.lock().unwrap().remove(&id.0) {
            Some(rx) => stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|line| (line, rx))
            })
            .boxed(),
            None => stream::empty().boxed(),
        }
    }

    async fn stats(&self) -> Result<NodeMetrics, DockerError> {
        self.maybe_hang().await;
        Ok(metrics())
    }

    async fn container_usage(&self, id: &ContainerId) -> Result<Option<(f32, u64)>, DockerError> {
        self.maybe_hang().await;
        let delay = *self.usage_delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        Ok(self.usage.lock().unwrap().get(&id.0).copied())
    }

    async fn database_network_exists(&self, name: &str) -> Result<bool, DockerError> {
        self.calls.lock().unwrap().push(format!("network?:{name}"));
        if network_database(name).is_none() {
            return Err(DockerError::InvalidName(name.to_string()));
        }
        let mut networks = self.networks.lock().unwrap();
        let exists = networks.contains(name);
        if self.vanish_checked_networks.load(Ordering::SeqCst) {
            networks.remove(name);
        }
        Ok(exists)
    }

    async fn ensure_network(&self, name: &str) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("network:{name}"));
        self.networks.lock().unwrap().insert(name.to_string());
        Ok(())
    }

    async fn remove(&self, id: &ContainerId) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("remove:{}", id.0));
        self.slow_remove().await;
        if self.fail_remove.load(Ordering::SeqCst) {
            return Err(DockerError::Api(format!("suppression de {} refusee", id.0)));
        }
        self.containers.lock().unwrap().remove(&id.0);
        self.health.lock().unwrap().remove(&id.0);
        self.attached.lock().unwrap().retain(|(a, _)| *a != id.0);
        Ok(())
    }

    async fn remove_with_volumes(&self, id: &ContainerId) -> Result<(), DockerError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove-v:{}", id.0));
        self.slow_remove().await;
        if self.fail_remove.load(Ordering::SeqCst) {
            return Err(DockerError::Api(format!("suppression de {} refusee", id.0)));
        }
        self.containers.lock().unwrap().remove(&id.0);
        self.health.lock().unwrap().remove(&id.0);
        self.attached.lock().unwrap().retain(|(a, _)| *a != id.0);
        Ok(())
    }

    async fn list_managed(
        &self,
        labels: &[(&str, &str)],
    ) -> Result<Vec<ManagedContainer>, DockerError> {
        let mut out: Vec<ManagedContainer> = self
            .containers
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, c)| {
                labels
                    .iter()
                    .all(|(k, v)| c.labels.get(*k).is_some_and(|x| x == v))
            })
            .map(|(id, c)| ManagedContainer {
                id: ContainerId(id.clone()),
                name: c.name.clone(),
                labels: c.labels.clone(),
                image: c.image.clone(),
                stopped: !c.running,
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn project_address(&self, id: &ContainerId) -> Result<Option<IpAddr>, DockerError> {
        Ok(self
            .containers
            .lock()
            .unwrap()
            .get(&id.0)
            .and_then(|c| c.ip))
    }

    async fn remove_network(&self, name: &str) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("rmnet:{name}"));
        if self.fail_network.load(Ordering::SeqCst) {
            return Err(DockerError::Api(format!("reseau {name} : refus")));
        }
        // Comme Docker : refuse tant qu'un conteneur du projet y est attache.
        if let Some(project) = network_project(name) {
            let project = project.to_string();
            let attached = self
                .containers
                .lock()
                .unwrap()
                .values()
                .any(|c| c.labels.get(PROJECT_LABEL) == Some(&project));
            if attached {
                return Err(DockerError::Api(format!("reseau {name} encore utilise")));
            }
        }
        // Comme Docker : refuse tant qu'un conteneur est rattache au reseau
        // d'une base.
        if network_database(name).is_some() {
            let containers = self.containers.lock().unwrap();
            let used = self
                .attached
                .lock()
                .unwrap()
                .iter()
                .any(|(id, n)| n == name && containers.contains_key(id));
            if used {
                return Err(DockerError::Api(format!("reseau {name} encore utilise")));
            }
        }
        self.networks.lock().unwrap().remove(name);
        Ok(())
    }

    async fn network_in_use(&self, name: &str) -> Result<bool, DockerError> {
        let project = network_project(name).map(|p| p.to_string());
        let attached = self.attached.lock().unwrap();
        Ok(self.containers.lock().unwrap().iter().any(|(id, c)| {
            (project.is_some() && c.labels.get(PROJECT_LABEL) == project.as_ref())
                || attached.iter().any(|(a, n)| a == id && n == name)
        }))
    }

    async fn project_networks(&self) -> Result<Vec<String>, DockerError> {
        let mut names: Vec<String> = self
            .networks
            .lock()
            .unwrap()
            .iter()
            .filter(|n| network_project(n).is_some())
            .cloned()
            .collect();
        names.sort();
        Ok(names)
    }

    async fn remove_project_volumes(&self, project: ProjectId) -> Result<usize, DockerError> {
        if self.fail_volumes.load(Ordering::SeqCst) {
            return Err(DockerError::Api("volumes : refus".into()));
        }
        let prefix = compose_project_prefix(project);
        let mut volumes = self.volumes.lock().unwrap();
        let doomed: Vec<String> = volumes
            .iter()
            .filter(|(name, labels)| is_project_volume(name, labels, &prefix))
            .map(|(name, _)| name.clone())
            .collect();
        for name in &doomed {
            self.calls.lock().unwrap().push(format!("rmvol:{name}"));
            volumes.remove(name);
        }
        Ok(doomed.len())
    }

    async fn remove_environment_volumes(
        &self,
        project: ProjectId,
        environment: EnvironmentId,
    ) -> Result<usize, DockerError> {
        if self.fail_volumes.load(Ordering::SeqCst) {
            return Err(DockerError::Api("volumes : refus".into()));
        }
        let mut volumes = self.volumes.lock().unwrap();
        let doomed: Vec<String> = volumes
            .iter()
            .filter(|(name, labels)| is_environment_volume(name, labels, project, environment))
            .map(|(name, _)| name.clone())
            .collect();
        for name in &doomed {
            self.calls.lock().unwrap().push(format!("rmvol:{name}"));
            volumes.remove(name);
        }
        Ok(doomed.len())
    }

    async fn remove_prepare_volumes(
        &self,
        deployment: Option<DeploymentId>,
    ) -> Result<usize, DockerError> {
        if self.fail_volumes.load(Ordering::SeqCst) {
            return Err(DockerError::Api("volumes : refus".into()));
        }
        // Monte : le bac a sable de son deploiement existe encore.
        let mounted: HashSet<String> = self
            .containers
            .lock()
            .unwrap()
            .values()
            .filter(|c| c.labels.get(ROLE_LABEL).is_some_and(|r| r == PREPARE_ROLE))
            .filter_map(|c| c.labels.get(DEPLOYMENT_LABEL).cloned())
            .collect();
        let mut volumes = self.volumes.lock().unwrap();
        let doomed: Vec<String> = volumes
            .iter()
            .filter(|(_, labels)| is_prepare_volume(labels, deployment))
            .filter(|(_, labels)| {
                labels
                    .get(DEPLOYMENT_LABEL)
                    .is_none_or(|d| !mounted.contains(d))
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in &doomed {
            self.calls.lock().unwrap().push(format!("rmvol:{name}"));
            volumes.remove(name);
        }
        Ok(doomed.len())
    }

    async fn remove_deployment_images(&self, deployment: DeploymentId) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("rmi:{deployment}"));
        let delay = *self.rmi_delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if self.fail_rmi.load(Ordering::SeqCst) {
            return Err(DockerError::Api("suppression d'image refusee".into()));
        }
        self.images
            .lock()
            .unwrap()
            .retain(|t| !ciphera_agent::docker::is_deployment_image(t, deployment));
        Ok(())
    }

    async fn image_deployments(&self) -> Result<Vec<DeploymentId>, DockerError> {
        let mut out: Vec<DeploymentId> = self
            .images
            .lock()
            .unwrap()
            .iter()
            .filter_map(|t| ciphera_agent::docker::image_deployment(t))
            .collect();
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// Nom, image, etiquettes et etat du conteneur (l'env n'est pas simule).
    async fn snapshot(&self, id: &ContainerId) -> Result<Option<ContainerSnapshot>, DockerError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("snapshot:{}", id.0));
        Ok(self
            .containers
            .lock()
            .unwrap()
            .get(&id.0)
            .map(|c| ContainerSnapshot {
                id: id.clone(),
                name: c.name.clone(),
                image: c.image.clone(),
                running: c.running,
                body: ContainerCreateBody {
                    image: Some(c.image.clone()),
                    labels: Some(c.labels.clone()),
                    ..Default::default()
                },
                // Rattachements explicites (reseaux de base) : rebranches
                // par `recreate`.
                networks: self
                    .attached
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(a, _)| *a == id.0)
                    .map(|(_, n)| (n.clone(), Default::default()))
                    .collect(),
            }))
    }

    /// Nouveau conteneur `restored-<nom>-<n>` (un autre du meme nom est
    /// supprime) ; le conteneur relu existe encore : rien n'est recree.
    async fn recreate(&self, snap: &ContainerSnapshot) -> Result<ContainerId, DockerError> {
        let n = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(format!("recreate:{}", snap.name));
            calls.len()
        };
        let delay = *self.recreate_delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if self.fail_recreate.load(Ordering::SeqCst) {
            return Err(DockerError::Api(format!(
                "recreation de {} refusee",
                snap.name
            )));
        }
        let mut containers = self.containers.lock().unwrap();
        if containers.contains_key(&snap.id.0) {
            return Ok(snap.id.clone());
        }
        let gone: HashSet<String> = containers
            .iter()
            .filter(|(_, c)| c.name == snap.name)
            .map(|(i, _)| i.clone())
            .collect();
        containers.retain(|_, c| c.name != snap.name);
        let id = format!("restored-{}-{n}", snap.name);
        {
            // Comme Docker (404 ignore sur un reseau de base supprime) ;
            // les rattachements de l'ancien conteneur partent avec lui.
            let networks = self.networks.lock().unwrap();
            let mut attached = self.attached.lock().unwrap();
            attached.retain(|(a, _)| !gone.contains(a));
            for (net, _) in &snap.networks {
                if network_database(net).is_some() && !networks.contains(net) {
                    continue;
                }
                attached.push((id.clone(), net.clone()));
            }
        }
        containers.insert(
            id.clone(),
            FakeContainer {
                name: snap.name.clone(),
                image: snap.image.clone(),
                labels: snap.body.labels.clone().unwrap_or_default(),
                ip: None,
                running: snap.running,
            },
        );
        Ok(ContainerId(id))
    }

    async fn pull_image(&self, image: &str) -> Result<(), DockerError> {
        self.pull_image_impl(image).await
    }

    /// Conteneur `id-<nom>`, arrete, rattache a son reseau.
    async fn create_container(&self, spec: &ContainerSpec) -> Result<ContainerId, DockerError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("create:{}", spec.name()));
        self.created.lock().unwrap().push(spec.clone());
        let mut containers = self.containers.lock().unwrap();
        if containers.values().any(|c| c.name == spec.name()) {
            return Err(DockerError::Api(format!("{} existe deja", spec.name())));
        }
        let id = format!("id-{}", spec.name());
        let mut labels: HashMap<String, String> = spec.labels().iter().cloned().collect();
        labels.insert(MANAGED_LABEL.to_string(), "true".to_string());
        labels.insert(SPEC_LABEL.to_string(), spec.fingerprint());
        containers.insert(
            id.clone(),
            FakeContainer {
                name: spec.name().to_string(),
                image: spec.image().to_string(),
                labels,
                ip: None,
                running: false,
            },
        );
        self.attached
            .lock()
            .unwrap()
            .push((id.clone(), spec.network().to_string()));
        Ok(ContainerId(id))
    }

    async fn start_container(&self, id: &ContainerId) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("start:{}", id.0));
        self.managed_id(id)?;
        self.set_running(&id.0, true);
        Ok(())
    }

    async fn upload_files(
        &self,
        id: &ContainerId,
        files: &[SecretFile],
    ) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("upload:{}", id.0));
        self.managed_id(id)?;
        if self.fail_upload.load(Ordering::SeqCst) {
            return Err(DockerError::Api("depot refuse".into()));
        }
        self.uploads.lock().unwrap().push((
            id.0.clone(),
            files
                .iter()
                .map(|f| UploadedFile {
                    path: f.path.to_string(),
                    uid: f.uid,
                    gid: f.gid,
                    content: f.content.to_vec(),
                })
                .collect(),
        ));
        Ok(())
    }

    async fn exec_stdin(
        &self,
        id: &ContainerId,
        user: &'static str,
        argv: &'static [&'static str],
        stdin: &[u8],
        _timeout: std::time::Duration,
    ) -> Result<ExecOutput, DockerError> {
        self.record_exec(id, user, argv, stdin);
        self.managed_id(id)?;
        let scripted = self.exec_script.lock().unwrap().pop_front();
        match scripted {
            Some(Scripted::Exit(exit_code)) => Ok(ExecOutput { exit_code }),
            Some(Scripted::Timeout) => Err(DockerError::ExecTimeout),
            Some(Scripted::Fail) => Err(DockerError::Api("exec coupe".into())),
            None => Ok(ExecOutput {
                exit_code: *self.exec_exit.lock().unwrap(),
            }),
        }
    }

    async fn exec_read(
        &self,
        id: &ContainerId,
        user: &'static str,
        argv: &'static [&'static str],
        stdin: &[u8],
        _timeout: std::time::Duration,
        max: usize,
    ) -> Result<Vec<u8>, DockerError> {
        self.record_exec(id, user, argv, stdin);
        self.managed_id(id)?;
        if argv.first() == Some(&"psql") && !stdin.is_empty() {
            let scripted = self.exec_script.lock().unwrap().pop_front();
            let exit_code = match scripted {
                Some(Scripted::Exit(code)) => code,
                Some(Scripted::Timeout) => return Err(DockerError::ExecTimeout),
                Some(Scripted::Fail) => return Err(DockerError::Api("exec coupe".into())),
                None => *self.exec_exit.lock().unwrap(),
            };
            if exit_code != 0 {
                return Err(DockerError::Api(format!(
                    "exec : code de sortie {exit_code}"
                )));
            }
            let mut out = self.sql_output.lock().unwrap().clone();
            out.truncate(max);
            return Ok(out);
        }
        let mut out = self
            .exec_output
            .lock()
            .unwrap()
            .get(argv.first().copied().unwrap_or_default())
            .cloned()
            .ok_or_else(|| DockerError::Api("exec : code de sortie 1".into()))?;
        out.truncate(max);
        Ok(out)
    }

    async fn network_endpoints(&self, network: &str) -> Result<Vec<EndpointOwner>, DockerError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("endpoints:{network}"));
        if self.fail_endpoints.load(Ordering::SeqCst) {
            return Err(DockerError::Api("reseau illisible".into()));
        }
        let containers = self.containers.lock().unwrap();
        let mut out: Vec<EndpointOwner> = self
            .attached
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, n)| n == network)
            .map(|(id, _)| match containers.get(id) {
                Some(c) => EndpointOwner {
                    id: ContainerId(id.clone()),
                    name: c.name.clone(),
                    labels: c.labels.clone(),
                },
                None => EndpointOwner {
                    id: ContainerId(id.clone()),
                    name: id.clone(),
                    labels: HashMap::new(),
                },
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn disconnect_network(&self, network: &str, id: &ContainerId) -> Result<(), DockerError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("disconnect:{network}:{}", id.0));
        self.attached
            .lock()
            .unwrap()
            .retain(|(a, n)| !(*a == id.0 && n == network));
        Ok(())
    }

    async fn ensure_volume(&self, name: &str, labels: &[(&str, &str)]) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("volume:{name}"));
        let mut volumes = self.volumes.lock().unwrap();
        if let Some(existing) = volumes.get(name) {
            return if existing.get(MANAGED_LABEL).is_some_and(|v| v == "true") {
                Ok(())
            } else {
                Err(DockerError::NotManaged(name.to_string()))
            };
        }
        let mut all: HashMap<String, String> = labels
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        all.insert(MANAGED_LABEL.to_string(), "true".to_string());
        volumes.insert(name.to_string(), all);
        Ok(())
    }

    async fn remove_volume(&self, name: &str) -> Result<(), DockerError> {
        let mut volumes = self.volumes.lock().unwrap();
        match volumes.get(name) {
            None => Ok(()),
            Some(l) if l.get(MANAGED_LABEL).is_some_and(|v| v == "true") => {
                self.calls.lock().unwrap().push(format!("rmvolume:{name}"));
                volumes.remove(name);
                Ok(())
            }
            Some(_) => Err(DockerError::NotManaged(name.to_string())),
        }
    }
}

impl FakeDocker {
    fn managed_id(&self, id: &ContainerId) -> Result<(), DockerError> {
        if self.containers.lock().unwrap().contains_key(&id.0) {
            Ok(())
        } else {
            Err(DockerError::Api(format!("conteneur {} absent", id.0)))
        }
    }

    fn record_exec(&self, id: &ContainerId, user: &str, argv: &[&str], stdin: &[u8]) {
        self.calls.lock().unwrap().push(format!(
            "exec:{}:{}",
            id.0,
            argv.first().copied().unwrap_or_default()
        ));
        self.execs.lock().unwrap().push(ExecCall {
            container: id.0.clone(),
            user: user.to_string(),
            argv: argv.iter().map(|a| a.to_string()).collect(),
            stdin: stdin.to_vec(),
        });
    }

    /// Conteneurs rattaches au reseau `network`.
    pub fn attached_to(&self, network: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .attached
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, n)| n == network)
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }
}

/// Operations des bases managees (`database`).
impl FakeDocker {
    pub async fn pull_image_impl(&self, image: &str) -> Result<(), DockerError> {
        self.calls.lock().unwrap().push(format!("pull:{image}"));
        let delay = *self.pull_delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if self.fail_pull.load(Ordering::SeqCst) {
            return Err(DockerError::Pull(image.to_string()));
        }
        Ok(())
    }
}

/// Chemin temporaire unique, supprime (avec les fichiers WAL de SQLite) a la fin.
pub struct TempPath(pub PathBuf);

impl TempPath {
    pub fn new(prefix: &str) -> Self {
        Self(std::env::temp_dir().join(format!("{prefix}-{}", shared::ids::DeploymentId::new())))
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut p = self.0.clone().into_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(p));
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
