//! Cycle de vie des bases sur le noeud : `ensure` (creation, mise a jour
//! d'image, invariant de lien), `remove`, mesures et rapports.
//!
//! Un verrou par base fait passer `ensure`, `remove`, les operations et les
//! mesures une a une ; un `ensure` identique a celui qui tourne (ou attend)
//! est fusionne (I5). Les ordres d'une base prennent ce verrou dans leur
//! ordre d'arrivee (`Turn`, pris dans la boucle de reception avant
//! `tokio::spawn`) : un `DatabaseOp` rejoue passe toujours apres
//! l'`EnsureDatabase` qui le precede sur le fil (revue Q09 N2). Les mots de
//! passe ne restent qu'en memoire (`EnvValue`, efface a la liberation), le
//! temps des mesures et des operations, et reviennent a chaque
//! `EnsureDatabase`.
//!
//! Operations (`op`) : rotation du mot de passe du compte application et
//! redemarrage. Accuse (I4, D7) :
//! - `ok: false` (message fixe de `Failure`) seulement quand l'operation n'a
//!   certainement pas ete appliquee : mot de passe hors forme, base absente,
//!   moteur indisponible avant l'instruction, refus certain du moteur
//!   (`engines::certainly_refused`). Resultat enregistre
//!   (`database_ops_done`) et rendu tel quel a chaque rejeu ;
//! - issue inconnue (instruction sans issue dans son delai, code de sortie
//!   non nul ambigu, exec coupe) : pas d'accuse, le plan de controle renvoie
//!   l'operation et l'instruction, idempotente, est rejouee. La tentative est
//!   notee dans l'etat local avant l'envoi de l'instruction : pour un
//!   `op_id` deja tente, un echec avant l'instruction n'est plus un
//!   « certainement pas applique » (le premier essai a pu l'appliquer) et
//!   reste une issue inconnue (revue Q07 I1) ;
//! - rotation appliquee : fichiers secrets redeposes (quatre essais au
//!   plus), puis `ok: true` dans tous les cas. Un rejeu d'une rotation
//!   enregistree `ok: true` la reapplique (un `EnsureDatabase` portant
//!   l'ancien mot de passe a pu passer entre-temps, revue Q09 I2) ; un
//!   redemarrage enregistre rend son resultat sans rien refaire ;
//! - depot en echec apres les quatre essais : marque persistante
//!   `secrets_stale`, et le prochain `EnsureDatabase` redepose les fichiers
//!   meme conteneur en marche, y compris apres un redemarrage de l'agent
//!   (revue Q07 I2) ;
//! - `Restart` : `ok: true` une fois la base prete, sinon `ok: false` avec
//!   un message fixe (le redemarrage a eu lieu, mais la base n'est pas
//!   utilisable ; son etat `Failed` est aussi rapporte).
//!
//! Exec de rotation sans issue dans son delai (revue Q04 M5) : Docker n'a
//! pas d'API pour l'arreter, et le processus pourrait appliquer plus tard un
//! mot de passe perime (apres une rotation suivante). Le conteneur de la base
//! est donc redemarre sous le verrou, ce qui tue tout processus, puis
//! l'agent attend qu'elle soit prete ; si ce redemarrage echoue, la base est
//! marquee (`stale_exec`, persistante : un redemarrage de l'agent ne
//! l'oublie pas) et toute operation suivante recommence par lui, sans
//! jamais lancer d'instruction en parallele. Ces redemarrages sont bornes a
//! `MAX_KILLS` par heure et par base : au-dela, l'operation reste d'issue
//! inconnue sans rien lancer (MongoDB et Redis n'ont pas de delai cote
//! serveur, et un exec peut expirer a chaque essai).
//!
//! Replicas (PostgreSQL, D8) : `spec.replicas` est l'etat voulu, applique a
//! chaque `EnsureDatabase` une fois le primaire pret (`ensure_replicas`).
//! Chaque replica est un conteneur `database_container(id, Some(n))` sur son
//! volume, seul sur le reseau de la base, qui copie le primaire une seule
//! fois par `pg_basebackup` avec son slot (`ciphera_r<n>`), en compte
//! replication (`REPLICATION` seul, mot de passe dans un fichier 0400), puis
//! tourne en attente (lecture seule). Un replica hors spec est supprime avec
//! son volume et son slot. La rotation du compte application et le
//! redemarrage du primaire n'y touchent pas : le compte suit par la
//! replication, et le flux reprend seul (slot garde par le primaire, WAL
//! borne par `max_slot_wal_keep_size`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use proto::{
    AgentToControl, DatabaseLink, DatabaseOpKind, DatabaseSpec, DatabaseState, DatabaseStatus,
    EnvValue, ReplicaStatus,
};
use shared::databases::{Engine, MAX_REPLICAS, valid_password};
use shared::ids::{DatabaseId, DeploymentId};
use tokio::sync::mpsc;

use super::engines;
use super::{Failure, message, messages};
use crate::docker::{
    COMPOSE_LABEL, COMPOSE_PROJECT_KEY, ContainerId, DATABASE_LABEL, DATABASE_ROLE,
    DEPLOYMENT_LABEL, DockerError, DockerOps, EndpointOwner, MANAGED_LABEL, ManagedContainer,
    PROJECT_LABEL, ROLE_LABEL, SPEC_LABEL, compose_project_name, database_container,
    database_network, database_volume,
};
use crate::ops::Operations;
use crate::state::{DatabaseRecord, StateDb};

/// Delais du cycle de vie d'une base.
#[derive(Clone, Copy, Debug)]
pub struct DatabaseConfig {
    /// Attente de `engines::ready` apres un demarrage (3 min).
    pub ready_timeout: Duration,
    /// Pause entre deux essais de `engines::ready`.
    pub ready_poll: Duration,
    /// Duree maximale d'un exec (pret, mesure).
    pub exec_timeout: Duration,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            ready_timeout: Duration::from_secs(180),
            ready_poll: Duration::from_secs(2),
            exec_timeout: Duration::from_secs(30),
        }
    }
}

/// Issue de l'attente d'une base prete.
enum Ready {
    Yes,
    /// Initialisation interrompue : l'image ne la rejouera jamais.
    Incomplete,
    TimedOut,
}

/// Sortie d'une mesure gardee au plus (un entier et un chemin).
const MAX_MEASURE_OUTPUT: usize = 256;
/// Sortie gardee au plus de l'entretien du primaire (slots perdus).
const MAX_UPKEEP_OUTPUT: usize = 4096;
/// Duree d'un essai de la garde d'un replica qui tournait deja (ordre
/// suivant, mesure) : jamais l'attente complete sous le verrou.
const REPLICA_PROBE: Duration = Duration::from_secs(5);

/// Replica voulu dont le conteneur existe (ou vient d'etre cree).
struct Target {
    n: u8,
    cid: ContainerId,
    stopped: bool,
    /// Cree pendant ce passage (donnees neuves ou copie a refaire).
    fresh: bool,
}

/// Nouveaux essais du depot des secrets apres une rotation appliquee.
const REUPLOAD_RETRIES: u32 = 3;
/// Pause entre deux essais de ce depot.
const REUPLOAD_PAUSE: Duration = Duration::from_secs(1);
/// Redemarrages au plus, par base et par `KILL_WINDOW`, pour tuer un exec
/// de rotation sans issue.
const MAX_KILLS: usize = 3;
const KILL_WINDOW: Duration = Duration::from_secs(3600);

/// File d'arrivee des ordres d'une base : rangs distribues dans l'ordre de
/// reception, servis dans cet ordre (le rang servi avance quand le precedent
/// a pris le verrou de la base, ou a renonce).
struct Queue {
    ranks: Mutex<Ranks>,
    served: tokio::sync::watch::Sender<u64>,
}

#[derive(Default)]
struct Ranks {
    next: u64,
    serving: u64,
    /// Rangs liberes avant leur tour (ordre abandonne ou fusionne).
    done: BTreeSet<u64>,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            ranks: Mutex::new(Ranks::default()),
            served: tokio::sync::watch::channel(0).0,
        }
    }
}

/// Rang d'un ordre dans la file de sa base (`Databases::turn`), a prendre
/// dans la boucle de reception, avant `tokio::spawn` : les taches partent
/// dans n'importe quel ordre, mais prennent le verrou de la base dans
/// celui-ci. Libere a sa liberation (ordre fusionne ou abandonne compris).
pub struct Turn {
    queue: Arc<Queue>,
    rank: u64,
}

impl std::fmt::Debug for Turn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Turn").field("rank", &self.rank).finish()
    }
}

impl Turn {
    async fn wait(&self) {
        let mut rx = self.queue.served.subscribe();
        // L'emetteur vit dans la file, tenue par ce rang : jamais ferme.
        let _ = rx.wait_for(|s| *s >= self.rank).await;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut r = self
            .queue
            .ranks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        r.done.insert(self.rank);
        loop {
            let serving = r.serving;
            if !r.done.remove(&serving) {
                break;
            }
            r.serving += 1;
        }
        self.queue.served.send_replace(r.serving);
    }
}

/// Issue d'une operation : accusee (`Done`) ou inconnue (ni accuse, ni
/// enregistrement : le plan de controle la renvoie).
enum Outcome {
    Done(Result<(), Failure>),
    Unknown,
}

#[derive(Default)]
struct Entry {
    /// Verrou de la base : `ensure`, `remove`, operations et mesures passent
    /// un a un.
    lock: Arc<tokio::sync::Mutex<()>>,
    /// File d'arrivee des ordres (prise du verrou dans cet ordre).
    queue: Arc<Queue>,
    /// Redemarrages recents faits pour tuer un exec (borne `MAX_KILLS`).
    kills: std::collections::VecDeque<tokio::time::Instant>,
    /// Spec d'un `ensure` en cours ou en attente (fusion des doublons).
    pending: Option<DatabaseSpec>,
    /// Derniere spec appliquee (mots de passe en memoire seulement).
    spec: Option<DatabaseSpec>,
    state: Option<DatabaseState>,
    /// Etat des replicas de `spec` par rang (absent : `Creating`).
    replicas: BTreeMap<u8, DatabaseState>,
    /// Replicas deja vus synchronises depuis la creation de leur conteneur :
    /// les autres, pas encore prets, sont en copie initiale (`Creating`).
    synced: BTreeSet<u8>,
    used_bytes: Option<u64>,
    connections: Option<u32>,
    /// Base retiree (`RemoveDatabase` accuse) : tout `EnsureDatabase`
    /// ulterieur de cet identifiant est ignore, sans rien recreer (revue
    /// Q04 M2, Q09 I1). Les ordres tournent chacun dans leur tache : un
    /// `ensure` parti avant le retrait peut s'executer apres lui. La marque
    /// n'a pas de donnee (ni spec, ni mot de passe) et dure jusqu'au
    /// redemarrage de l'agent : le plan de controle ne tire jamais deux fois
    /// le meme identifiant et cesse d'envoyer une base supprimee (ligne
    /// effacee avant le `RemoveDatabase`), et les ordres d'avant un
    /// redemarrage sont perdus avec la connexion.
    removed: bool,
}

/// Bases managees du noeud.
pub struct Databases<D> {
    docker: Arc<D>,
    state: StateDb,
    ops: Operations,
    cfg: DatabaseConfig,
    entries: Mutex<HashMap<DatabaseId, Entry>>,
}

impl<D> std::fmt::Debug for Databases<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Databases").finish_non_exhaustive()
    }
}

/// Envoie un rapport s'il passe les limites du protocole (I4) : un rapport
/// hors limites fermerait le lien cote plan de controle. Jamais le cas avec
/// les messages fixes ; journalise sans son contenu sinon.
pub async fn report(outbox: &mpsc::Sender<AgentToControl>, msg: AgentToControl) {
    if let Err(e) = msg.validate() {
        tracing::error!("rapport de base hors limites, non envoye : {e}");
        return;
    }
    let _ = outbox.send(msg).await;
}

fn failed(text: &str) -> DatabaseState {
    DatabaseState::Failed {
        message: text.to_string(),
    }
}

fn op_result(
    op_id: uuid::Uuid,
    database_id: DatabaseId,
    ok: bool,
    message: Option<String>,
) -> AgentToControl {
    AgentToControl::DatabaseOpResult {
        op_id,
        database_id,
        ok,
        message,
    }
}

fn label<'a>(labels: &'a HashMap<String, String>, key: &str) -> &'a str {
    labels.get(key).map_or("", String::as_str)
}

/// Le conteneur est la base `id` ou un de ses replicas : nom attendu,
/// etiquettes posees par l'agent.
fn is_member(id: DatabaseId, name: &str, labels: &HashMap<String, String>) -> bool {
    label(labels, MANAGED_LABEL) == "true"
        && label(labels, ROLE_LABEL) == DATABASE_ROLE
        && label(labels, DATABASE_LABEL) == id.to_string()
        && std::iter::once(None)
            .chain((1..=MAX_REPLICAS).map(Some))
            .any(|r| database_container(id, r) == name)
}

/// Le conteneur appartient a l'environnement lie : conteneur gere du projet
/// dont le deploiement est enregistre pour cet environnement ou en cours
/// pour lui, ou service de son projet Compose stable.
fn is_linked(
    ep: &EndpointOwner,
    link: &DatabaseLink,
    in_progress: &HashSet<DeploymentId>,
    recorded: &HashSet<DeploymentId>,
) -> bool {
    let labels = &ep.labels;
    if label(labels, MANAGED_LABEL) != "true"
        || label(labels, PROJECT_LABEL) != link.project_id.to_string()
    {
        return false;
    }
    let deployment = labels
        .get(DEPLOYMENT_LABEL)
        .and_then(|d| d.parse::<DeploymentId>().ok());
    if deployment.is_some_and(|d| in_progress.contains(&d) || recorded.contains(&d)) {
        return true;
    }
    let stable = compose_project_name(link.project_id, link.environment_id);
    label(labels, COMPOSE_LABEL) == stable || label(labels, COMPOSE_PROJECT_KEY) == stable
}

impl<D: DockerOps> Databases<D> {
    /// Partage l'etat local et le registre des operations du `Deployer`
    /// (poignees `Clone` sur un `Arc`, jamais une copie du registre).
    pub fn new(docker: Arc<D>, state: StateDb, ops: Operations) -> Self {
        Self {
            docker,
            state,
            ops,
            cfg: DatabaseConfig::default(),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_config(mut self, cfg: DatabaseConfig) -> Self {
        self.cfg = cfg;
        self
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<DatabaseId, Entry>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Rang du prochain ordre de la base `id` (voir `Turn`).
    pub fn turn(&self, id: DatabaseId) -> Turn {
        let queue = self.entries().entry(id).or_default().queue.clone();
        let rank = {
            let mut r = queue
                .ranks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let rank = r.next;
            r.next += 1;
            rank
        };
        Turn { queue, rank }
    }

    /// Verrou de la base `id`, pris a son tour (`turn`).
    async fn acquire(&self, id: DatabaseId, turn: Turn) -> tokio::sync::OwnedMutexGuard<()> {
        turn.wait().await;
        let lock = self.entries().entry(id).or_default().lock.clone();
        let guard = lock.lock_owned().await;
        // Au suivant : il attendra le verrou, toujours avant les rangs
        // plus lointains.
        drop(turn);
        guard
    }

    fn set_state(&self, id: DatabaseId, state: DatabaseState) {
        self.entries().entry(id).or_default().state = Some(state);
    }

    /// Rapport de la base `id` (etat connu), replicas de sa spec seulement.
    fn status_of(id: DatabaseId, e: &Entry) -> Option<DatabaseStatus> {
        let state = e.state.clone()?;
        let replicas = e
            .spec
            .as_ref()
            .map(|s| {
                s.replicas
                    .iter()
                    .take(usize::from(MAX_REPLICAS))
                    .map(|&index| ReplicaStatus {
                        index,
                        state: e
                            .replicas
                            .get(&index)
                            .cloned()
                            .unwrap_or(DatabaseState::Creating),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(DatabaseStatus {
            database_id: id,
            state,
            replicas,
            used_bytes: e.used_bytes,
            connections: e.connections,
        })
    }

    async fn report_status(&self, id: DatabaseId, outbox: &mpsc::Sender<AgentToControl>) {
        let status = self.entries().get(&id).and_then(|e| Self::status_of(id, e));
        if let Some(status) = status {
            report(outbox, AgentToControl::DatabaseStatus(status)).await;
        }
    }

    /// Rapports de toutes les bases connues en memoire.
    pub async fn statuses(&self) -> Vec<DatabaseStatus> {
        let entries = self.entries();
        let mut out: Vec<DatabaseStatus> = entries
            .iter()
            .filter_map(|(id, e)| Self::status_of(*id, e))
            .collect();
        out.sort_by_key(|s| s.database_id.0);
        out
    }

    /// `ControlToAgent::EnsureDatabase` : cree ou met a jour la base, puis
    /// rapporte son etat (`DatabaseStatus`, a chaque ordre).
    pub async fn ensure(&self, spec: DatabaseSpec, outbox: &mpsc::Sender<AgentToControl>) {
        let turn = self.turn(spec.database_id);
        self.ensure_in(turn, spec, outbox).await;
    }

    /// `ensure` a son rang d'arrivee (`turn`, pris pour cette base).
    pub async fn ensure_in(
        &self,
        turn: Turn,
        spec: DatabaseSpec,
        outbox: &mpsc::Sender<AgentToControl>,
    ) {
        let id = spec.database_id;
        {
            let mut map = self.entries();
            let e = map.entry(id).or_default();
            if e.removed {
                tracing::warn!("base {id} : deja retiree de ce serveur, etat voulu ignore");
                return;
            }
            if e.pending.as_ref() == Some(&spec) {
                tracing::debug!("base {id} : ordre identique deja en cours, fusionne");
                return;
            }
            e.pending = Some(spec.clone());
        }
        let _one = self.acquire(id, turn).await;
        // Retiree pendant l'attente du verrou : rien n'est recree.
        if self.entries().get(&id).is_some_and(|e| e.removed) {
            tracing::warn!("base {id} : retiree pendant l'attente, etat voulu ignore");
            return;
        }
        let state = self.ensure_locked(&spec, outbox).await;
        // Replicas une fois le primaire pret (autre moteur : refuses) ;
        // sinon, derniers etats connus.
        let with_replicas = state == DatabaseState::Running || !spec.engine.supports_replicas();
        // Etat du primaire rapporte avant l'etape des replicas quand elle
        // peut durer (revue Q08 I2) : un premier deploiement n'attend pas
        // leur copie initiale.
        let early = with_replicas && !spec.replicas.is_empty();
        {
            let mut map = self.entries();
            let e = map.entry(id).or_default();
            if state != DatabaseState::Running {
                e.connections = None;
            }
            e.state = Some(state);
            e.spec = Some(spec.clone());
        }
        if early {
            self.report_status(id, outbox).await;
        }
        let replicas = if with_replicas {
            Some(self.ensure_replicas(&spec).await)
        } else {
            None
        };
        {
            let mut map = self.entries();
            let e = map.entry(id).or_default();
            if e.pending.as_ref() == Some(&spec) {
                e.pending = None;
            }
            if let Some(replicas) = replicas {
                e.replicas = replicas;
            }
        }
        self.report_status(id, outbox).await;
    }

    async fn ensure_locked(
        &self,
        spec: &DatabaseSpec,
        outbox: &mpsc::Sender<AgentToControl>,
    ) -> DatabaseState {
        let id = spec.database_id;
        if !engines::supported(spec.engine) {
            return failed(messages::UNSUPPORTED_ENGINE);
        }
        let image = spec.image.0.as_str();
        if !spec.engine.versions().iter().any(|v| v.image == image) {
            tracing::warn!("base {id} : image hors catalogue refusee");
            return failed(messages::IMAGE_OUTSIDE_CATALOG);
        }
        let network = database_network(id);
        if let Err(e) = self.docker.ensure_network(&network).await {
            tracing::warn!("base {id} : reseau : {e}");
            return failed(messages::NETWORK_FAILED);
        }
        if let Err(e) = self.enforce_link(id, spec.link.as_ref()).await {
            tracing::warn!("base {id} : reseau, detachement : {e}");
            return failed(messages::NETWORK_FAILED);
        }
        let desired = engines::container_spec(spec, None);
        let fingerprint = desired.fingerprint();
        let existing = match self.find_container(id, None).await {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("base {id} : conteneur illisible : {e}");
                return failed(messages::START_FAILED);
            }
        };
        let container = match existing {
            Some(c) if c.labels.get(SPEC_LABEL) == Some(&fingerprint) => {
                let stale = match self.state.database_marks(id) {
                    Ok(m) => m.secrets_stale,
                    Err(e) => {
                        tracing::warn!("base {id} : etat local : {e}");
                        false
                    }
                };
                if stale && !c.stopped {
                    // Depot en retard apres une rotation (revue Q07 I2) :
                    // refait, conteneur en marche.
                    let Some(files) = engines::secret_files(spec) else {
                        return failed(messages::NO_RANDOM);
                    };
                    match self.docker.upload_files(&c.id, &files).await {
                        Ok(()) => {
                            tracing::info!("base {id} : secrets en retard redeposes");
                            self.clear_secrets_stale(id);
                        }
                        Err(e) => tracing::warn!("base {id} : depot des secrets en retard : {e}"),
                    }
                }
                if c.stopped {
                    // Secrets redeposes : un arret entre la creation et le
                    // depot ne laisse jamais un conteneur sans eux.
                    let Some(files) = engines::secret_files(spec) else {
                        return failed(messages::NO_RANDOM);
                    };
                    if let Err(e) = self.docker.upload_files(&c.id, &files).await {
                        tracing::warn!("base {id} : depot des secrets : {e}");
                        return failed(messages::START_FAILED);
                    }
                    self.clear_secrets_stale(id);
                    if let Err(e) = self.docker.start_container(&c.id).await {
                        tracing::warn!("base {id} : demarrage : {e}");
                        return failed(messages::START_FAILED);
                    }
                }
                c.id
            }
            other => {
                self.set_state(id, DatabaseState::Creating);
                self.report_status(id, outbox).await;
                match self.create(spec, &desired, other).await {
                    Ok(cid) => cid,
                    Err(state) => return state,
                }
            }
        };
        match self.wait_ready(spec, &container).await {
            Ready::Yes => {}
            Ready::Incomplete => {
                tracing::warn!("base {id} : initialisation incomplete");
                return failed(messages::INIT_INCOMPLETE);
            }
            Ready::TimedOut => {
                tracing::warn!("base {id} : pas prete apres {:?}", self.cfg.ready_timeout);
                return failed(messages::NOT_READY);
            }
        }
        let record = DatabaseRecord {
            database_id: id,
            engine: spec.engine,
            image: image.to_string(),
            spec_hash: fingerprint,
        };
        if let Err(e) = self.state.put_database(&record) {
            tracing::warn!("base {id} : etat local : {e}");
        }
        DatabaseState::Running
    }

    /// Image, puis (ancien conteneur retire) volume, creation, depot des
    /// secrets et demarrage. Image introuvable : l'ancien conteneur reste.
    async fn create(
        &self,
        spec: &DatabaseSpec,
        desired: &crate::docker::ContainerSpec,
        old: Option<ManagedContainer>,
    ) -> Result<ContainerId, DatabaseState> {
        let id = spec.database_id;
        if let Err(e) = self.docker.pull_image(&spec.image.0).await {
            tracing::warn!("base {id} : image : {e}");
            return Err(failed(messages::IMAGE_NOT_FOUND));
        }
        let start_failed = |what: &str, e: DockerError| {
            tracing::warn!("base {id} : {what} : {e}");
            failed(messages::START_FAILED)
        };
        if let Some(old) = old {
            tracing::info!("base {id} : spec modifiee, conteneur recree sur le meme volume");
            // Arret propre (signal d'arret de l'image, delai) avant le
            // retrait, jamais un SIGKILL sur une base en marche.
            self.docker
                .stop(&old.id)
                .await
                .map_err(|e| start_failed("arret de l'ancien conteneur", e))?;
            self.docker
                .remove(&old.id)
                .await
                .map_err(|e| start_failed("retrait de l'ancien conteneur", e))?;
        }
        let id_label = id.to_string();
        self.docker
            .ensure_volume(
                &database_volume(id, None),
                &[(DATABASE_LABEL, id_label.as_str())],
            )
            .await
            .map_err(|e| start_failed("volume", e))?;
        let Some(files) = engines::secret_files(spec) else {
            return Err(failed(messages::NO_RANDOM));
        };
        let cid = self
            .docker
            .create_container(desired)
            .await
            .map_err(|e| start_failed("creation", e))?;
        if let Err(e) = self.docker.upload_files(&cid, &files).await {
            // Jamais un conteneur sans ses secrets : il est retire.
            let _ = self.docker.remove(&cid).await;
            return Err(start_failed("depot des secrets", e));
        }
        drop(files);
        self.clear_secrets_stale(id);
        self.docker
            .start_container(&cid)
            .await
            .map_err(|e| start_failed("demarrage", e))?;
        tracing::info!("base {id} : conteneur cree et demarre");
        Ok(cid)
    }

    /// `engines::ready` reussit avant `ready_timeout` ; un code
    /// d'initialisation incomplete arrete l'attente.
    async fn wait_ready(&self, spec: &DatabaseSpec, container: &ContainerId) -> Ready {
        let Some(plan) = engines::ready(spec) else {
            return Ready::TimedOut;
        };
        let deadline = tokio::time::Instant::now() + self.cfg.ready_timeout;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Ready::TimedOut;
            }
            let ran = self
                .docker
                .exec_stdin(
                    container,
                    plan.user,
                    plan.argv,
                    &plan.stdin,
                    self.cfg.exec_timeout.min(left),
                )
                .await;
            match ran {
                Ok(out) if out.exit_code == 0 => return Ready::Yes,
                Ok(out) if engines::init_incomplete(spec.engine, out.exit_code) => {
                    return Ready::Incomplete;
                }
                _ => {}
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(self.cfg.ready_poll.min(left)).await;
        }
    }

    /// Replicas de la spec (PostgreSQL, primaire pret), etat voulu applique
    /// tel quel a chaque `EnsureDatabase` (passer de N a M replicas, dans les
    /// deux sens, est idempotent et rejouable) :
    /// 1. replicas hors spec arretes ;
    /// 2. replicas voulus absents (ou a la spec changee) crees sans demarrage,
    ///    sur leur volume : ce sont les `targets`, seuls rangs qui gardent ou
    ///    recoivent un slot ;
    /// 3. entretien du primaire (`engines::primary_upkeep`), toujours, sans
    ///    raccourci : tout slot `ciphera_r%` hors des `targets` est supprime
    ///    (aucun slot ne survit a son replica, meme apres une creation en
    ///    echec ou un retrait interrompu), les slots manquants crees, et un
    ///    slot perdu (`wal_status = 'lost'`) recree ;
    /// 4. replica dont le slot etait perdu : recree sur un volume neuf (ses
    ///    donnees ne peuvent plus rattraper le primaire) ;
    /// 5. entretien reussi : replicas hors spec supprimes avec leur volume ;
    /// 6. replicas voulus arretes : fichiers deposes, puis demarrage, jamais
    ///    sans leur slot ;
    /// 7. attente (`ready_timeout`) des seuls replicas demarres pendant ce
    ///    passage ; un seul essai court pour ceux qui tournaient deja. Un
    ///    replica jamais synchronise depuis sa creation reste `Creating`
    ///    (copie initiale en cours), ensuite `REPLICA_NOT_SYNCED`.
    ///
    /// Autre moteur : chaque replica demande est refuse, rien n'est cree.
    async fn ensure_replicas(&self, spec: &DatabaseSpec) -> BTreeMap<u8, DatabaseState> {
        let id = spec.database_id;
        let wanted = &spec.replicas;
        let every = |text: &str| -> BTreeMap<u8, DatabaseState> {
            wanted.iter().map(|&n| (n, failed(text))).collect()
        };
        if !spec.engine.supports_replicas() {
            if !wanted.is_empty() {
                tracing::warn!("base {id} : replicas refuses (PostgreSQL seulement)");
            }
            return every(messages::REPLICAS_POSTGRES_ONLY);
        }
        let label = id.to_string();
        let members = match self
            .docker
            .list_managed(&[
                (DATABASE_LABEL, label.as_str()),
                (ROLE_LABEL, DATABASE_ROLE),
            ])
            .await
        {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("base {id} : replicas illisibles : {e}");
                return every(messages::START_FAILED);
            }
        };
        let member = |n: Option<u8>| {
            let name = database_container(id, n);
            members
                .iter()
                .find(|c| c.name == name && is_member(id, &c.name, &c.labels))
                .cloned()
        };
        let Some(primary) = member(None) else {
            return every(messages::START_FAILED);
        };
        let mut states: BTreeMap<u8, DatabaseState> = BTreeMap::new();

        // 1. Replicas hors spec : arretes proprement (plus d'emetteur de WAL).
        let mut unwanted: Vec<(u8, ManagedContainer)> = Vec::new();
        for n in (1..=MAX_REPLICAS).filter(|n| !wanted.contains(n)) {
            match member(Some(n)) {
                Some(c) => {
                    if !c.stopped
                        && let Err(e) = self.docker.stop(&c.id).await
                    {
                        tracing::warn!("base {id} : arret du replica {n} : {e}");
                    }
                    unwanted.push((n, c));
                }
                None => {
                    if let Err(e) = self
                        .docker
                        .remove_volume(&database_volume(id, Some(n)))
                        .await
                    {
                        tracing::warn!("base {id} : volume du replica {n} : {e}");
                    }
                }
            }
        }

        // 2. Replicas voulus : conteneur a jour, cree sans demarrage.
        let mut targets: Vec<Target> = Vec::new();
        for &n in wanted {
            let desired = engines::replica_spec(spec, n);
            let fingerprint = desired.fingerprint();
            let existing = member(Some(n));
            if let Some(c) = &existing
                && c.labels.get(SPEC_LABEL) == Some(&fingerprint)
            {
                targets.push(Target {
                    n,
                    cid: c.id.clone(),
                    stopped: c.stopped,
                    fresh: false,
                });
                continue;
            }
            match self.create_replica(spec, n, &desired, existing).await {
                Ok(cid) => targets.push(Target {
                    n,
                    cid,
                    stopped: true,
                    fresh: true,
                }),
                Err(state) => {
                    states.insert(n, state);
                }
            }
        }

        // 3. Entretien du primaire : slots des seuls `targets`.
        let ranks: Vec<u8> = targets.iter().map(|t| t.n).collect();
        let upkeep = self
            .primary_upkeep(spec.database_id, &primary.id, &ranks)
            .await;

        // 4. Slot perdu : replica recree sur un volume neuf.
        if let Some(lost) = &upkeep {
            let mut kept = Vec::with_capacity(targets.len());
            for mut t in targets {
                if lost.contains(&t.n) {
                    tracing::warn!("base {id} : slot du replica {} perdu, copie refaite", t.n);
                    match self.rebuild_replica(spec, t.n, &t.cid).await {
                        Ok(cid) => {
                            t.cid = cid;
                            t.stopped = true;
                            t.fresh = true;
                        }
                        Err(state) => {
                            states.insert(t.n, state);
                            continue;
                        }
                    }
                }
                kept.push(t);
            }
            targets = kept;
        }

        // 5. Replicas hors spec supprimes avec leur volume, slot libere.
        if upkeep.is_some() {
            for (n, c) in &unwanted {
                match self.docker.remove_with_volumes(&c.id).await {
                    Ok(()) => {
                        if let Err(e) = self
                            .docker
                            .remove_volume(&database_volume(id, Some(*n)))
                            .await
                        {
                            tracing::warn!("base {id} : volume du replica {n} : {e}");
                        } else {
                            tracing::info!("base {id} : replica {n} supprime");
                        }
                    }
                    Err(e) => tracing::warn!("base {id} : suppression du replica {n} : {e}"),
                }
            }
        }

        // 6. Demarrage des replicas voulus arretes.
        {
            let mut map = self.entries();
            let e = map.entry(id).or_default();
            for t in targets.iter().filter(|t| t.fresh) {
                e.synced.remove(&t.n);
            }
            e.synced.retain(|n| wanted.contains(n));
        }
        let mut started: Vec<(u8, ContainerId)> = Vec::new();
        let mut running: Vec<(u8, ContainerId)> = Vec::new();
        for t in targets {
            let n = t.n;
            if !t.stopped {
                running.push((n, t.cid));
                continue;
            }
            if upkeep.is_none() {
                states.insert(n, failed(messages::START_FAILED));
                continue;
            }
            let Some(files) = engines::replica_secret_files(spec) else {
                tracing::warn!("base {id} : replica {n} sans mot de passe de replication");
                states.insert(n, failed(messages::START_FAILED));
                continue;
            };
            if let Err(e) = self.docker.upload_files(&t.cid, &files).await {
                tracing::warn!("base {id} : depot des fichiers du replica {n} : {e}");
                states.insert(n, failed(messages::START_FAILED));
                continue;
            }
            drop(files);
            if let Err(e) = self.docker.start_container(&t.cid).await {
                tracing::warn!("base {id} : demarrage du replica {n} : {e}");
                states.insert(n, failed(messages::START_FAILED));
                continue;
            }
            tracing::info!("base {id} : replica {n} demarre");
            started.push((n, t.cid));
        }

        // 7. Attente des replicas demarres ; un essai pour les autres.
        let mut ready = self.wait_replicas(started).await;
        for (n, cid) in running {
            ready.insert(n, self.probe_replica(&cid).await);
        }
        states.extend(self.replica_outcomes(id, ready));
        states
    }

    /// Entretien du primaire (`engines::primary_upkeep`) ; `Some(rangs des
    /// slots perdus)` s'il a reussi, `None` sinon.
    async fn primary_upkeep(
        &self,
        id: DatabaseId,
        primary: &ContainerId,
        targets: &[u8],
    ) -> Option<Vec<u8>> {
        let plan = engines::primary_upkeep(targets);
        match self
            .docker
            .exec_read(
                primary,
                plan.user,
                plan.argv,
                &plan.stdin,
                self.cfg.exec_timeout,
                MAX_UPKEEP_OUTPUT,
            )
            .await
        {
            Ok(out) => Some(engines::lost_slots(&out)),
            Err(e) => {
                tracing::warn!("base {id} : entretien du primaire (pg_hba, slots) : {e}");
                None
            }
        }
    }

    /// Replica `n` a slot perdu : arrete, supprime avec son volume, puis
    /// recree sans demarrage sur un volume neuf (`create_replica` sans ancien
    /// conteneur ; le slot vient d'etre recree).
    async fn rebuild_replica(
        &self,
        spec: &DatabaseSpec,
        n: u8,
        cid: &ContainerId,
    ) -> Result<ContainerId, DatabaseState> {
        let id = spec.database_id;
        let start_failed = |what: &str, e: DockerError| {
            tracing::warn!("base {id} : replica {n}, {what} : {e}");
            failed(messages::START_FAILED)
        };
        self.docker
            .stop(cid)
            .await
            .map_err(|e| start_failed("arret", e))?;
        self.docker
            .remove_with_volumes(cid)
            .await
            .map_err(|e| start_failed("suppression", e))?;
        self.create_replica(spec, n, &engines::replica_spec(spec, n), None)
            .await
    }

    /// Replica `n` cree sans demarrage. Ancien conteneur a la spec perimee :
    /// arrete proprement puis retire, volume garde (son slot l'est aussi).
    /// Sans conteneur, le volume du rang est supprime d'abord : son slot a pu
    /// etre supprime puis recree entre-temps (retrait du volume en echec,
    /// recreation en echec), et un ancien volume redemanderait du WAL deja
    /// recycle sans jamais se resynchroniser ; la copie initiale repart de
    /// zero.
    async fn create_replica(
        &self,
        spec: &DatabaseSpec,
        n: u8,
        desired: &crate::docker::ContainerSpec,
        old: Option<ManagedContainer>,
    ) -> Result<ContainerId, DatabaseState> {
        let id = spec.database_id;
        let start_failed = |what: &str, e: DockerError| {
            tracing::warn!("base {id} : replica {n}, {what} : {e}");
            failed(messages::START_FAILED)
        };
        if let Some(old) = old {
            tracing::info!("base {id} : replica {n} recree sur le meme volume");
            self.docker
                .stop(&old.id)
                .await
                .map_err(|e| start_failed("arret de l'ancien conteneur", e))?;
            self.docker
                .remove(&old.id)
                .await
                .map_err(|e| start_failed("retrait de l'ancien conteneur", e))?;
        } else {
            self.docker
                .remove_volume(&database_volume(id, Some(n)))
                .await
                .map_err(|e| start_failed("ancien volume", e))?;
        }
        let id_label = id.to_string();
        self.docker
            .ensure_volume(
                &database_volume(id, Some(n)),
                &[(DATABASE_LABEL, id_label.as_str())],
            )
            .await
            .map_err(|e| start_failed("volume", e))?;
        self.docker
            .create_container(desired)
            .await
            .map_err(|e| start_failed("creation", e))
    }

    /// Un essai de `engines::replica_ready`, borne a `REPLICA_PROBE`.
    async fn probe_replica(&self, cid: &ContainerId) -> bool {
        let plan = engines::replica_ready();
        matches!(
            self.docker
                .exec_stdin(
                    cid,
                    plan.user,
                    plan.argv,
                    &plan.stdin,
                    self.cfg.exec_timeout.min(REPLICA_PROBE),
                )
                .await,
            Ok(o) if o.exit_code == 0
        )
    }

    /// Attente commune des replicas `pending` (`ready_timeout` en tout) :
    /// pret (`true`) des que `engines::replica_ready` reussit.
    async fn wait_replicas(&self, mut pending: Vec<(u8, ContainerId)>) -> BTreeMap<u8, bool> {
        let mut out = BTreeMap::new();
        let plan = engines::replica_ready();
        let deadline = tokio::time::Instant::now() + self.cfg.ready_timeout;
        while !pending.is_empty() {
            let mut left_over = Vec::new();
            for (n, cid) in pending {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                let ready = !left.is_zero()
                    && matches!(
                        self.docker
                            .exec_stdin(
                                &cid,
                                plan.user,
                                plan.argv,
                                &plan.stdin,
                                self.cfg.exec_timeout.min(left),
                            )
                            .await,
                        Ok(o) if o.exit_code == 0
                    );
                if ready {
                    out.insert(n, true);
                } else {
                    left_over.push((n, cid));
                }
            }
            pending = left_over;
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                break;
            }
            if !pending.is_empty() {
                tokio::time::sleep(self.cfg.ready_poll.min(left)).await;
            }
        }
        out.extend(pending.into_iter().map(|(n, _)| (n, false)));
        out
    }

    /// Etats des replicas d'apres leur garde : `Running` (et synchronise
    /// depuis sa creation) ; sinon `Creating` tant qu'il ne l'a jamais ete
    /// (copie initiale en cours), puis `REPLICA_NOT_SYNCED`.
    fn replica_outcomes(
        &self,
        id: DatabaseId,
        ready: BTreeMap<u8, bool>,
    ) -> BTreeMap<u8, DatabaseState> {
        let mut map = self.entries();
        let e = map.entry(id).or_default();
        ready
            .into_iter()
            .map(|(n, ok)| {
                let state = if ok {
                    e.synced.insert(n);
                    DatabaseState::Running
                } else if e.synced.contains(&n) {
                    tracing::warn!("base {id} : replica {n} n'est plus synchronise");
                    failed(messages::REPLICA_NOT_SYNCED)
                } else {
                    DatabaseState::Creating
                };
                (n, state)
            })
            .collect()
    }

    /// Conteneur de la base (`replica` : `None` pour le primaire), reconnu
    /// par son nom et les etiquettes posees par l'agent.
    async fn find_container(
        &self,
        id: DatabaseId,
        replica: Option<u8>,
    ) -> Result<Option<ManagedContainer>, DockerError> {
        let label = id.to_string();
        let name = database_container(id, replica);
        Ok(self
            .docker
            .list_managed(&[
                (DATABASE_LABEL, label.as_str()),
                (ROLE_LABEL, DATABASE_ROLE),
            ])
            .await?
            .into_iter()
            .find(|c| c.name == name))
    }

    /// Invariant de lien (D9) : detache du reseau de la base tout conteneur
    /// qui n'est ni la base, ni un replica, ni (lien present) un conteneur
    /// de l'environnement lie. Operations en cours lues avant la liste des
    /// points d'acces (un conteneur cree avant son enregistrement reste),
    /// etat local apres (une operation finie entre-temps l'a deja ecrit).
    async fn enforce_link(
        &self,
        id: DatabaseId,
        link: Option<&DatabaseLink>,
    ) -> Result<(), DockerError> {
        let network = database_network(id);
        let in_progress: HashSet<DeploymentId> = link
            .map(|l| {
                self.ops
                    .of_environment(l.project_id, l.environment_id)
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        let endpoints = self.docker.network_endpoints(&network).await?;
        let recorded: HashSet<DeploymentId> = match link {
            Some(l) => self
                .state
                .deployments()
                .map_err(|e| DockerError::Api(format!("etat local : {e}")))?
                .into_iter()
                .filter(|r| {
                    r.project == Some(l.project_id) && r.environment == Some(l.environment_id)
                })
                .map(|r| r.deployment.deployment_id)
                .collect(),
            None => HashSet::new(),
        };
        for ep in endpoints {
            if is_member(id, &ep.name, &ep.labels)
                || link.is_some_and(|l| is_linked(&ep, l, &in_progress, &recorded))
            {
                continue;
            }
            tracing::info!("base {id} : conteneur {} detache de son reseau", ep.name);
            self.docker.disconnect_network(&network, &ep.id).await?;
        }
        Ok(())
    }

    /// Reapplique l'invariant de lien (D9) des bases `ids` avec leur derniere
    /// spec connue : apres une restauration Compose qui a rebranche des
    /// conteneurs a leur reseau (lien retire pendant le deploiement). Base
    /// sans spec connue (agent redemarre) : rien, le prochain
    /// `EnsureDatabase` s'en charge.
    pub async fn reenforce(&self, ids: &[DatabaseId]) {
        for &id in ids {
            let lock = match self.entries().get(&id) {
                Some(e) if e.spec.is_some() => e.lock.clone(),
                _ => continue,
            };
            let _one = lock.lock().await;
            let link = self
                .entries()
                .get(&id)
                .and_then(|e| e.spec.as_ref().map(|s| s.link));
            let Some(link) = link else { continue };
            if let Err(e) = self.enforce_link(id, link.as_ref()).await {
                tracing::warn!("base {id} : reseau, detachement apres restauration : {e}");
            }
        }
    }

    /// `ControlToAgent::RemoveDatabase` : detache tout conteneur du reseau
    /// de la base (applications comprises, sans quoi Docker refuse de
    /// supprimer le reseau), supprime conteneurs, volumes et reseau, puis
    /// accuse `DatabaseRemoved`, aussi quand il n'y avait rien. Sur un
    /// echec, pas d'accuse : le plan de controle renvoie l'ordre.
    pub async fn remove(&self, id: DatabaseId, outbox: &mpsc::Sender<AgentToControl>) {
        let turn = self.turn(id);
        self.remove_in(turn, id, outbox).await;
    }

    /// `remove` a son rang d'arrivee (`turn`, pris pour cette base).
    pub async fn remove_in(
        &self,
        turn: Turn,
        id: DatabaseId,
        outbox: &mpsc::Sender<AgentToControl>,
    ) {
        let _one = self.acquire(id, turn).await;
        if let Err(e) = self.remove_locked(id).await {
            tracing::warn!("base {id} : suppression incomplete : {e}");
            return;
        }
        if let Err(e) = self.state.remove_database(id) {
            tracing::warn!("base {id} : etat local : {e}");
            return;
        }
        // Mots de passe oublies (effaces de la memoire) ; seuls restent le
        // verrou et la marque de retrait.
        if let Some(e) = self.entries().get_mut(&id) {
            *e = Entry {
                lock: e.lock.clone(),
                queue: e.queue.clone(),
                removed: true,
                ..Entry::default()
            };
        }
        tracing::info!("base {id} supprimee de ce serveur");
        report(outbox, AgentToControl::DatabaseRemoved { database_id: id }).await;
    }

    async fn remove_locked(&self, id: DatabaseId) -> Result<(), DockerError> {
        let network = database_network(id);
        for ep in self.docker.network_endpoints(&network).await? {
            if !is_member(id, &ep.name, &ep.labels) {
                tracing::info!("base {id} : conteneur {} detache avant retrait", ep.name);
                self.docker.disconnect_network(&network, &ep.id).await?;
            }
        }
        let label = id.to_string();
        for c in self
            .docker
            .list_managed(&[(DATABASE_LABEL, label.as_str())])
            .await?
        {
            if is_member(id, &c.name, &c.labels) {
                self.docker.remove_with_volumes(&c.id).await?;
            }
        }
        for replica in std::iter::once(None).chain((1..=MAX_REPLICAS).map(Some)) {
            self.docker
                .remove_volume(&database_volume(id, replica))
                .await?;
        }
        self.docker.remove_network(&network).await
    }

    /// `ControlToAgent::DatabaseOp` : rotation du mot de passe du compte
    /// application ou redemarrage, accuse par `DatabaseOpResult` selon la
    /// semantique du module (jamais accuse sur une issue inconnue).
    pub async fn op(
        &self,
        op_id: uuid::Uuid,
        id: DatabaseId,
        op: DatabaseOpKind,
        outbox: &mpsc::Sender<AgentToControl>,
    ) {
        let turn = self.turn(id);
        self.op_in(turn, op_id, id, op, outbox).await;
    }

    /// `op` a son rang d'arrivee (`turn`, pris pour cette base).
    pub async fn op_in(
        &self,
        turn: Turn,
        op_id: uuid::Uuid,
        id: DatabaseId,
        op: DatabaseOpKind,
        outbox: &mpsc::Sender<AgentToControl>,
    ) {
        let _one = self.acquire(id, turn).await;
        let rotation = matches!(op, DatabaseOpKind::RotatePassword { .. });
        // Etat local illisible : l'operation a pu partir avant (issue
        // inconnue), un echec de cet essai ne prouve donc rien (revue Q07,
        // N1) ; elle est traitee comme deja tentee.
        let (recorded, unreadable) = match self.state.database_op_done(op_id) {
            Ok(r) => (r, false),
            Err(e) => {
                tracing::warn!(
                    "base {id} : operation {op_id} : etat local illisible ({e}) : traitee comme \
                     deja tentee"
                );
                (None, true)
            }
        };
        if let Some(done) = &recorded
            && let Some(ok) = done.ok
            && (!ok || !rotation)
        {
            tracing::info!("base {id} : operation {op_id} deja faite, resultat enregistre rendu");
            // Message relu de l'etat local : seulement s'il est de la liste
            // fixe.
            let text = done
                .message
                .as_deref()
                .and_then(|m| messages::ALL.iter().find(|f| **f == m))
                .map(|m| (*m).to_string());
            report(outbox, op_result(op_id, id, ok, text)).await;
            return;
        }
        // Instruction deja partie une fois pour cet `op_id` (issue inconnue,
        // rotation deja accusee `ok`, ou etat local illisible) : un echec de
        // cet essai ne prouve plus rien.
        let attempted = recorded.is_some() || unreadable;
        let outcome = match &op {
            DatabaseOpKind::RotatePassword { password } => {
                self.rotate_locked(op_id, id, password.expose()).await
            }
            DatabaseOpKind::Restart => self.restart_locked(id, outbox).await,
        };
        let result = match outcome {
            Outcome::Done(r) => r,
            Outcome::Unknown => {
                tracing::warn!(
                    "base {id} : operation {op_id} d'issue inconnue : pas d'accuse, elle sera \
                     renvoyee"
                );
                return;
            }
        };
        if attempted && let Err(f) = result {
            tracing::warn!(
                "base {id} : operation {op_id} deja tentee, non reappliquee ({}) : pas d'accuse",
                message(f)
            );
            return;
        }
        if let Err(e) =
            self.state
                .put_database_op_done(op_id, result.is_ok(), result.err().map(message))
        {
            tracing::warn!("base {id} : operation {op_id} : etat local : {e}");
        }
        match result {
            Ok(()) => tracing::info!("base {id} : operation {op_id} appliquee"),
            Err(f) => tracing::warn!("base {id} : operation {op_id} refusee : {}", message(f)),
        }
        report(
            outbox,
            op_result(
                op_id,
                id,
                result.is_ok(),
                result.err().map(|f| message(f).to_string()),
            ),
        )
        .await;
    }

    /// Spec en memoire d'une base connue et non retiree ; sinon l'echec :
    /// base absente, ou indisponible si son conteneur existe (agent
    /// redemarre, `EnsureDatabase` pas encore recu).
    async fn known_spec(&self, id: DatabaseId) -> Result<DatabaseSpec, Failure> {
        let (spec, removed) = {
            let map = self.entries();
            match map.get(&id) {
                Some(e) => (e.spec.clone(), e.removed),
                None => (None, false),
            }
        };
        if let Some(spec) = spec.filter(|_| !removed) {
            return Ok(spec);
        }
        if removed {
            return Err(Failure::DatabaseMissing);
        }
        match self.find_container(id, None).await {
            Ok(None) => Err(Failure::DatabaseMissing),
            Ok(Some(_)) | Err(_) => Err(Failure::EngineUnavailable),
        }
    }

    /// Conteneur primaire en marche, sinon l'echec certain.
    async fn running_primary(&self, id: DatabaseId) -> Result<ContainerId, Failure> {
        match self.find_container(id, None).await {
            Ok(Some(c)) if !c.stopped => Ok(c.id),
            Ok(Some(_)) => Err(Failure::EngineUnavailable),
            Ok(None) => Err(Failure::DatabaseMissing),
            Err(e) => {
                tracing::warn!("base {id} : conteneur illisible : {e}");
                Err(Failure::EngineUnavailable)
            }
        }
    }

    /// Redemarre le conteneur `container` pour tuer un exec peut-etre
    /// encore en cours, puis attend la base prete ; sur un echec, ou au-dela
    /// de `MAX_KILLS` redemarrages dans `KILL_WINDOW`, la base reste marquee
    /// (`stale_exec`, persistante). `true` si l'exec est certainement mort.
    async fn kill_execs(&self, spec: &DatabaseSpec, container: &ContainerId) -> bool {
        let id = spec.database_id;
        let now = tokio::time::Instant::now();
        let spent = {
            let mut map = self.entries();
            let e = map.entry(id).or_default();
            while e
                .kills
                .front()
                .is_some_and(|t| now.duration_since(*t) >= KILL_WINDOW)
            {
                e.kills.pop_front();
            }
            let spent = e.kills.len() >= MAX_KILLS;
            if !spent {
                e.kills.push_back(now);
            }
            spent
        };
        let killed = if spent {
            tracing::warn!(
                "base {id} : {MAX_KILLS} redemarrages dans l'heure pour un exec sans issue : \
                 pas de nouveau redemarrage"
            );
            false
        } else {
            match self.docker.restart(container).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("base {id} : redemarrage apres un exec sans issue : {e}");
                    false
                }
            }
        };
        self.set_stale_exec(id, !killed);
        if killed && !matches!(self.wait_ready(spec, container).await, Ready::Yes) {
            tracing::warn!("base {id} : pas prete apres le redemarrage qui tue l'exec");
        }
        killed
    }

    fn set_stale_exec(&self, id: DatabaseId, stale: bool) {
        match self.state.set_stale_exec(id, stale) {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!("base {id} : marque d'exec non enregistree (base inconnue)")
            }
            Err(e) => tracing::warn!("base {id} : etat local : {e}"),
        }
    }

    fn stale_exec(&self, id: DatabaseId) -> bool {
        match self.state.database_marks(id) {
            Ok(m) => m.stale_exec,
            Err(e) => {
                // Dans le doute, l'exec est tue avant l'instruction.
                tracing::warn!("base {id} : etat local : {e}");
                true
            }
        }
    }

    fn set_secrets_stale(&self, id: DatabaseId) {
        if let Err(e) = self.state.set_secrets_stale(id, true) {
            tracing::warn!("base {id} : etat local : {e}");
        }
    }

    fn clear_secrets_stale(&self, id: DatabaseId) {
        if let Err(e) = self.state.set_secrets_stale(id, false) {
            tracing::warn!("base {id} : etat local : {e}");
        }
    }

    async fn rotate_locked(&self, op_id: uuid::Uuid, id: DatabaseId, password: &str) -> Outcome {
        if !valid_password(password) {
            return Outcome::Done(Err(Failure::Refused));
        }
        let spec = match self.known_spec(id).await {
            Ok(s) => s,
            Err(f) => return Outcome::Done(Err(f)),
        };
        let container = match self.running_primary(id).await {
            Ok(c) => c,
            Err(f) => return Outcome::Done(Err(f)),
        };
        if self.stale_exec(id) && !self.kill_execs(&spec, &container).await {
            return Outcome::Unknown;
        }
        // Moteur pret avant l'instruction : sinon, certainement pas
        // appliquee (par cet essai).
        let Some(ready) = engines::ready(&spec) else {
            return Outcome::Done(Err(Failure::EngineUnavailable));
        };
        let left = self.cfg.exec_timeout;
        match self
            .docker
            .exec_stdin(&container, ready.user, ready.argv, &ready.stdin, left)
            .await
        {
            Ok(out) if out.exit_code == 0 => {}
            Ok(_) => return Outcome::Done(Err(Failure::EngineUnavailable)),
            Err(DockerError::ExecTimeout) => return Outcome::Done(Err(Failure::Timeout)),
            Err(e) => {
                tracing::warn!("base {id} : garde avant la rotation : {e}");
                return Outcome::Done(Err(Failure::EngineUnavailable));
            }
        }
        drop(ready);
        let Some(plan) = engines::rotate(&spec, password) else {
            return Outcome::Done(Err(Failure::NoRandom));
        };
        // Tentative notee avant l'envoi (revue Q07 I1) : sans elle, rien ne
        // part.
        if let Err(e) = self.state.mark_database_op_attempted(op_id) {
            tracing::warn!("base {id} : operation {op_id} : etat local : {e}");
            return Outcome::Done(Err(Failure::EngineUnavailable));
        }
        let ran = self
            .docker
            .exec_stdin(&container, plan.user, plan.argv, &plan.stdin, left)
            .await;
        drop(plan);
        match ran {
            Ok(out) if out.exit_code == 0 => {}
            Ok(out) if engines::certainly_refused(spec.engine, out.exit_code) => {
                tracing::warn!("base {id} : instruction de rotation refusee par le moteur");
                return Outcome::Done(Err(Failure::EngineRefused));
            }
            // Refus du moteur ou connexion perdue apres l'envoi : rien ne
            // permet de les distinguer, l'issue reste inconnue.
            Ok(out) => {
                tracing::warn!(
                    "base {id} : instruction de rotation en echec (code {})",
                    out.exit_code
                );
                return Outcome::Unknown;
            }
            Err(e) => {
                // L'exec a pu demarrer et tourner encore : tue avant tout
                // autre ordre de la base.
                tracing::warn!("base {id} : instruction de rotation sans issue : {e}");
                self.kill_execs(&spec, &container).await;
                return Outcome::Unknown;
            }
        }
        let mut applied = spec;
        applied.app_password = EnvValue::new(password.to_string());
        self.reupload(id, &container, &applied).await;
        // Spec en memoire a jour (un `EnsureDatabase` la remplacera).
        if let Some(e) = self.entries().get_mut(&id)
            && e.spec.is_some()
        {
            e.spec = Some(applied);
        }
        Outcome::Done(Ok(()))
    }

    /// Fichiers secrets redeposes apres une rotation appliquee, pour qu'un
    /// redemarrage garde le nouveau mot de passe (ACL de Redis, empreintes de
    /// MariaDB, fichiers de MySQL et MongoDB) : quatre essais au plus ; sinon
    /// la marque persistante `secrets_stale` fait redeposer les fichiers au
    /// prochain `EnsureDatabase` (l'operation reste appliquee).
    async fn reupload(&self, id: DatabaseId, container: &ContainerId, spec: &DatabaseSpec) {
        for attempt in 0..=REUPLOAD_RETRIES {
            if attempt > 0 {
                tokio::time::sleep(REUPLOAD_PAUSE).await;
            }
            let Some(files) = engines::secret_files(spec) else {
                tracing::warn!("base {id} : secrets apres la rotation : aleatoire indisponible");
                continue;
            };
            match self.docker.upload_files(container, &files).await {
                Ok(()) => {
                    self.clear_secrets_stale(id);
                    return;
                }
                Err(e) => tracing::warn!(
                    "base {id} : depot des secrets apres la rotation, essai {} : {e}",
                    attempt + 1
                ),
            }
        }
        self.set_secrets_stale(id);
        tracing::warn!(
            "base {id} : secrets non redeposes apres la rotation ; le mot de passe est applique \
             au moteur, les fichiers seront redeposes au prochain etat voulu"
        );
    }

    /// Redemarre le primaire puis les replicas de la spec, et attend que la
    /// base soit prete (etat rapporte) : `ok: true` seulement si elle l'est.
    /// Tue aussi tout exec reste en cours.
    async fn restart_locked(
        &self,
        id: DatabaseId,
        outbox: &mpsc::Sender<AgentToControl>,
    ) -> Outcome {
        let spec = match self.known_spec(id).await {
            Ok(s) => s,
            Err(f) => return Outcome::Done(Err(f)),
        };
        let container = match self.find_container(id, None).await {
            Ok(Some(c)) => c.id,
            Ok(None) => return Outcome::Done(Err(Failure::DatabaseMissing)),
            Err(e) => {
                tracing::warn!("base {id} : conteneur illisible : {e}");
                return Outcome::Done(Err(Failure::EngineUnavailable));
            }
        };
        if let Err(e) = self.docker.restart(&container).await {
            tracing::warn!("base {id} : redemarrage : {e}");
            return Outcome::Unknown;
        }
        self.set_stale_exec(id, false);
        for &index in &spec.replicas {
            match self.find_container(id, Some(index)).await {
                // Un replica arrete (jamais demarre sans son slot ni ses
                // fichiers) le reste : le prochain etat voulu le demarre.
                Ok(Some(r)) if !r.stopped => {
                    if let Err(e) = self.docker.restart(&r.id).await {
                        tracing::warn!("base {id} : redemarrage du replica {index} : {e}");
                    }
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("base {id} : replica {index} illisible : {e}"),
            }
        }
        tracing::info!("base {id} : redemarree");
        let (state, result) = match self.wait_ready(&spec, &container).await {
            Ready::Yes => (DatabaseState::Running, Ok(())),
            Ready::Incomplete => (
                failed(messages::INIT_INCOMPLETE),
                Err(Failure::InitIncomplete),
            ),
            Ready::TimedOut => (failed(messages::NOT_READY), Err(Failure::NotReady)),
        };
        {
            let mut map = self.entries();
            let e = map.entry(id).or_default();
            if state != DatabaseState::Running {
                e.connections = None;
            }
            e.state = Some(state);
        }
        self.report_status(id, outbox).await;
        Outcome::Done(result)
    }

    /// Mesures des bases pretes : connexions actives, et taille des donnees
    /// si `with_size` ; puis rapport de chacune. Une base occupee (ordre en
    /// cours) est sautee. Sortie des execs bornee, jamais journalisee.
    pub async fn measure(&self, with_size: bool, outbox: &mpsc::Sender<AgentToControl>) {
        // Commandes construites depuis la spec en memoire (Redis y lit son
        // mot de passe administration).
        type Target = (
            DatabaseId,
            Engine,
            Arc<tokio::sync::Mutex<()>>,
            Option<engines::ExecPlan>,
            Vec<u8>,
        );
        let targets: Vec<Target> = self
            .entries()
            .iter()
            .filter(|(_, e)| e.state == Some(DatabaseState::Running))
            .filter_map(|(id, e)| {
                let spec = e.spec.as_ref()?;
                Some((
                    *id,
                    spec.engine,
                    e.lock.clone(),
                    engines::connections(spec),
                    spec.replicas.clone(),
                ))
            })
            .collect();
        for (id, engine, lock, connections_plan, replicas) in targets {
            let Ok(_one) = lock.try_lock() else {
                continue;
            };
            let Ok(Some(c)) = self.find_container(id, None).await else {
                continue;
            };
            let connections = match connections_plan {
                Some(plan) => self
                    .read(&c.id, &plan)
                    .await
                    .and_then(|out| engines::parse_connections(engine, &out)),
                None => None,
            };
            let used = if with_size {
                match engines::size(engine) {
                    Some(plan) => self
                        .read(&c.id, &plan)
                        .await
                        .and_then(|out| engines::parse_count(&out)),
                    None => None,
                }
            } else {
                None
            };
            let replica_states = if engine.supports_replicas() {
                self.replica_states(id, &replicas).await
            } else {
                BTreeMap::new()
            };
            {
                let mut map = self.entries();
                let Some(e) = map.get_mut(&id) else {
                    continue;
                };
                e.connections = connections;
                if used.is_some() {
                    e.used_bytes = used;
                }
                e.replicas.extend(replica_states);
            }
            self.report_status(id, outbox).await;
        }
    }

    /// Etat courant des replicas `replicas` (un essai court de
    /// `engines::replica_ready` chacun, `REPLICA_PROBE`) : un replica qui a
    /// fini sa copie initiale passe `Running`, un replica qui perd son flux
    /// `REPLICA_NOT_SYNCED`. Un echec de creation ou de demarrage
    /// (`START_FAILED`) n'est pas reecrit : seul le prochain ordre le reprend.
    async fn replica_states(&self, id: DatabaseId, replicas: &[u8]) -> BTreeMap<u8, DatabaseState> {
        let known: BTreeMap<u8, DatabaseState> = self
            .entries()
            .get(&id)
            .map(|e| e.replicas.clone())
            .unwrap_or_default();
        let mut ready = BTreeMap::new();
        for &n in replicas {
            if matches!(known.get(&n), Some(DatabaseState::Failed { message })
                if message != messages::REPLICA_NOT_SYNCED)
            {
                continue;
            }
            let ok = match self.find_container(id, Some(n)).await {
                Ok(Some(c)) if !c.stopped => self.probe_replica(&c.id).await,
                _ => false,
            };
            ready.insert(n, ok);
        }
        self.replica_outcomes(id, ready)
    }

    /// Sortie bornee d'une mesure (jamais journalisee) ; `None` sur un
    /// echec.
    async fn read(&self, container: &ContainerId, plan: &engines::ExecPlan) -> Option<Vec<u8>> {
        self.docker
            .exec_read(
                container,
                plan.user,
                plan.argv,
                &plan.stdin,
                self.cfg.exec_timeout,
                MAX_MEASURE_OUTPUT,
            )
            .await
            .ok()
    }
}
