//! Registre des agents connectes : envoi d'un ordre a un serveur, diffusion
//! des messages recus de tous les agents.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use proto::{AgentToControl, ControlToAgent, ServerOpOutcome, error_code};
use quinn::{Connection, VarInt};
use shared::ids::ServerId;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

use crate::domain::logs::cap_received;
use crate::domain::logs::rate::LineBucket;

/// Ordres en attente d'ecriture par agent ; au-dela, `send` echoue.
pub const OUTBOX_CAPACITY: usize = 256;
const EVENTS_CAPACITY: usize = 1024;
/// Issues d'actions serveur en attente du suivi (`agents::ops::run`).
const OP_RESULTS_CAPACITY: usize = 256;

/// Issue d'une action serveur rapportee par l'agent d'un serveur.
pub type OpResult = (ServerId, Uuid, ServerOpOutcome);
/// Lignes de journal en attente par abonne (canal a part : un flot de
/// lignes ne fait jamais perdre un message de deploiement).
const LOGS_CAPACITY: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub enum SendError {
    /// Aucun agent connecte pour ce serveur.
    NotConnected,
    /// File d'envoi de l'agent pleine.
    Busy,
    /// Variante inconnue de la version du protocole negociee avec l'agent
    /// (`proto::min_version`) : agent a mettre a jour.
    Unsupported,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => f.write_str("agent non connecte"),
            Self::Busy => f.write_str("file d'envoi de l'agent pleine"),
            Self::Unsupported => {
                f.write_str("ordre inconnu de la version du protocole de l'agent (a mettre a jour)")
            }
        }
    }
}

impl std::error::Error for SendError {}

struct Slot {
    generation: u64,
    /// Version du protocole negociee avec l'agent.
    version: u16,
    outbox: mpsc::Sender<ControlToAgent>,
    /// `None` : agent dans le meme processus (`attach_channel`).
    conn: Option<Connection>,
    /// Fin de validite (secondes Unix) du certificat presente sur cette
    /// connexion.
    cert_not_after: Option<i64>,
    /// Certificat (DER) presente sur cette connexion : renouvellement force
    /// (`agents::ops`, `Renewals::request_agent_forced`).
    leaf: Option<Vec<u8>>,
}

impl Slot {
    fn close(&self, reason: &[u8]) {
        if let Some(conn) = &self.conn {
            conn.close(VarInt::from_u32(error_code::NONE), reason);
        }
    }
}

struct Inner {
    agents: Mutex<HashMap<ServerId, Slot>>,
    /// Derniere connexion refusee par serveur (version du protocole
    /// differente) : affichee comme etat du serveur jusqu'a une connexion
    /// reussie.
    link_errors: Mutex<HashMap<ServerId, String>>,
    events: broadcast::Sender<(ServerId, AgentToControl)>,
    logs: broadcast::Sender<(ServerId, AgentToControl)>,
    /// Issues d'actions serveur (`ServerOpResult`) : canal dedie a un seul
    /// consommateur, jamais la diffusion commune (le mot de passe root n'est
    /// ni clone par abonne ni garde dans l'anneau de diffusion).
    op_results: Mutex<Option<mpsc::Sender<OpResult>>>,
    /// Debit des lignes de journal par agent (applique avant la diffusion).
    log_rates: Mutex<HashMap<ServerId, LineBucket>>,
    next_generation: AtomicU64,
}

#[derive(Clone)]
pub struct AgentRegistry {
    inner: Arc<Inner>,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for AgentRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentRegistry").finish_non_exhaustive()
    }
}

impl AgentRegistry {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                agents: Mutex::new(HashMap::new()),
                link_errors: Mutex::new(HashMap::new()),
                events: broadcast::channel(EVENTS_CAPACITY).0,
                logs: broadcast::channel(LOGS_CAPACITY).0,
                op_results: Mutex::new(None),
                log_rates: Mutex::new(HashMap::new()),
                next_generation: AtomicU64::new(1),
            }),
        }
    }

    fn agents(&self) -> MutexGuard<'_, HashMap<ServerId, Slot>> {
        // Aucune operation ne panique sous ce verrou : un poison est sans
        // consequence sur la table.
        self.inner
            .agents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Met `msg` dans la file d'envoi de l'agent `server`. Un ordre plus
    /// recent que la version negociee avec l'agent est refuse
    /// (`Unsupported`) : l'agent ne saurait pas le lire.
    pub fn send(&self, server: ServerId, msg: ControlToAgent) -> Result<(), SendError> {
        let agents = self.agents();
        let slot = agents.get(&server).ok_or(SendError::NotConnected)?;
        if proto::min_version(&msg) > slot.version {
            return Err(SendError::Unsupported);
        }
        slot.outbox.try_send(msg).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => SendError::Busy,
            mpsc::error::TrySendError::Closed(_) => SendError::NotConnected,
        })
    }

    /// Messages recus de tous les agents, a partir de maintenant, hors
    /// lignes de journal (`subscribe_logs`).
    pub fn subscribe(&self) -> broadcast::Receiver<(ServerId, AgentToControl)> {
        self.inner.events.subscribe()
    }

    /// Issues d'actions serveur recues de tous les agents, a partir de
    /// maintenant, pour un seul consommateur (`agents::ops::run`) : un
    /// nouvel appel remplace le precedent, dont le canal se ferme.
    pub fn take_op_results(&self) -> mpsc::Receiver<OpResult> {
        let (tx, rx) = mpsc::channel(OP_RESULTS_CAPACITY);
        *self
            .inner
            .op_results
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tx);
        rx
    }

    /// Lignes de journal (`LogLine`) recues de tous les agents, a partir de
    /// maintenant.
    pub fn subscribe_logs(&self) -> broadcast::Receiver<(ServerId, AgentToControl)> {
        self.inner.logs.subscribe()
    }

    /// Serveurs dont un agent est connecte.
    pub fn connected(&self) -> Vec<ServerId> {
        self.agents().keys().copied().collect()
    }

    pub fn is_connected(&self, server: ServerId) -> bool {
        self.agents().contains_key(&server)
    }

    /// Version du protocole negociee avec l'agent connecte de `server`.
    pub fn version(&self, server: ServerId) -> Option<u16> {
        self.agents().get(&server).map(|slot| slot.version)
    }

    /// Fin de validite (secondes Unix) du certificat que l'agent connecte
    /// de `server` a presente ; `None` hors ligne ou agent sans connexion
    /// QUIC.
    pub fn cert_not_after(&self, server: ServerId) -> Option<i64> {
        self.agents()
            .get(&server)
            .and_then(|slot| slot.cert_not_after)
    }

    /// Certificat (DER) que l'agent connecte de `server` a presente ;
    /// `None` hors ligne ou agent sans connexion QUIC.
    pub fn leaf(&self, server: ServerId) -> Option<Vec<u8>> {
        self.agents()
            .get(&server)
            .and_then(|slot| slot.leaf.clone())
    }

    /// Vrai si la connexion courante de `server` est bien `generation`
    /// (celle renvoyee par `attach`) : une connexion remplacee par une plus
    /// recente ne doit plus ecrire l'etat du serveur (adresse, version,
    /// derniere connexion).
    pub(crate) fn is_current(&self, server: ServerId, generation: u64) -> bool {
        self.agents()
            .get(&server)
            .is_some_and(|slot| slot.generation == generation)
    }

    fn link_errors(&self) -> MutexGuard<'_, HashMap<ServerId, String>> {
        self.inner
            .link_errors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Note le refus de la connexion de `server` (affiche comme son etat).
    pub fn set_link_error(&self, server: ServerId, message: String) {
        self.link_errors().insert(server, message);
    }

    /// Cause du dernier refus de la connexion de `server`, effacee par une
    /// connexion reussie.
    pub fn link_error(&self, server: ServerId) -> Option<String> {
        self.link_errors().get(&server).cloned()
    }

    /// Ferme la connexion de l'agent `server` (il se reconnectera).
    ///
    /// Revocation d'un serveur : poser `revoked_at` en base, PUIS appeler
    /// `disconnect`. Une connexion en cours d'acceptation relit
    /// l'autorisation apres s'etre inscrite (`transport`) : soit elle est
    /// deja inscrite et `disconnect` la ferme, soit sa relecture voit la
    /// revocation.
    pub fn disconnect(&self, server: ServerId) {
        if let Some(slot) = self.agents().remove(&server) {
            slot.close(b"deconnexion");
        }
    }

    /// Inscrit la connexion authentifiee de `server`, en version negociee
    /// `version`, avec le certificat presente (`leaf`, DER) ; une connexion
    /// precedente du meme serveur est fermee. Renvoie la generation (pour
    /// `detach`) et la file des ordres a ecrire.
    pub(crate) fn attach(
        &self,
        server: ServerId,
        conn: Connection,
        version: u16,
        leaf: Vec<u8>,
    ) -> (u64, mpsc::Receiver<ControlToAgent>) {
        self.attach_slot(server, Some(conn), version, Some(leaf))
    }

    /// Inscrit un agent sans connexion QUIC (agent dans le meme processus,
    /// tests), en version `PROTO_VERSION` : les ordres pour `server`
    /// arrivent sur la file renvoyee. Une connexion precedente du meme
    /// serveur est fermee.
    pub fn attach_channel(&self, server: ServerId) -> mpsc::Receiver<ControlToAgent> {
        self.attach_slot(server, None, proto::PROTO_VERSION, None).1
    }

    /// Comme [`attach_channel`](Self::attach_channel), en version negociee
    /// `version` et avec le certificat presente `leaf` (DER), comme une
    /// connexion QUIC (tests).
    pub fn attach_channel_as(
        &self,
        server: ServerId,
        version: u16,
        leaf: Option<Vec<u8>>,
    ) -> mpsc::Receiver<ControlToAgent> {
        self.attach_slot(server, None, version, leaf).1
    }

    fn attach_slot(
        &self,
        server: ServerId,
        conn: Option<Connection>,
        version: u16,
        leaf: Option<Vec<u8>>,
    ) -> (u64, mpsc::Receiver<ControlToAgent>) {
        let cert_not_after = leaf
            .as_deref()
            .and_then(pki::validity_unix)
            .map(|(_, not_after)| not_after);
        let generation = self.inner.next_generation.fetch_add(1, Ordering::Relaxed);
        self.link_errors().remove(&server);
        let (outbox, rx) = mpsc::channel(OUTBOX_CAPACITY);
        let previous = self.agents().insert(
            server,
            Slot {
                generation,
                version,
                outbox,
                conn,
                cert_not_after,
                leaf,
            },
        );
        if let Some(old) = previous {
            old.close(b"remplacee");
        }
        (generation, rx)
    }

    /// Retire la connexion `generation` de `server` si c'est toujours elle.
    pub(crate) fn detach(&self, server: ServerId, generation: u64) {
        let mut agents = self.agents();
        if agents
            .get(&server)
            .is_some_and(|s| s.generation == generation)
        {
            agents.remove(&server);
        }
    }

    /// Diffuse un message recu de l'agent `server` aux abonnes : les lignes
    /// de journal sur leur propre canal, le reste sur `subscribe`. Une ligne
    /// de journal est limitee avant d'entrer dans le canal : debit de
    /// `AGENT_LINES_PER_SEC` lignes par seconde et par agent (les autres
    /// sont ignorees, comptees pour `take_ignored`), ligne brute plafonnee a
    /// `MAX_RECEIVED_LINE_BYTES` (la coupe a 16 Kio vient apres le masquage).
    pub fn publish(&self, server: ServerId, msg: AgentToControl) {
        self.publish_at(server, msg, Instant::now());
    }

    fn publish_at(&self, server: ServerId, msg: AgentToControl, now: Instant) {
        let msg = match msg {
            AgentToControl::LogLine(mut line) => {
                let admitted = self
                    .log_rates()
                    .entry(server)
                    .or_insert_with(|| LineBucket::new(now))
                    .admit(line.target, now);
                if !admitted {
                    return;
                }
                line.line = cap_received(line.line);
                let _ = self
                    .inner
                    .logs
                    .send((server, AgentToControl::LogLine(line)));
                return;
            }
            AgentToControl::ServerOpResult { op_id, outcome } => {
                let results = self
                    .inner
                    .op_results
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                // Perdue (et effacee) sans suivi ou file pleine : l'action
                // finira sans reponse.
                match results.map(|tx| tx.try_send((server, op_id, outcome))) {
                    Some(Ok(())) => {}
                    Some(Err(_)) => tracing::warn!(
                        server_id = %server, %op_id, "issue d'action serveur perdue (suivi plein ou arrete)"
                    ),
                    None => tracing::warn!(
                        server_id = %server, %op_id, "issue d'action serveur sans suivi"
                    ),
                }
                return;
            }
            msg => msg,
        };
        // Sans abonne, le message est simplement ignore.
        let _ = self.inner.events.send((server, msg));
    }

    fn log_rates(&self) -> MutexGuard<'_, HashMap<ServerId, LineBucket>> {
        self.inner
            .log_rates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Lignes de journal ignorees par le debit, par agent, depuis le dernier
    /// appel : (agent, nombre, derniere cible touchee).
    pub fn take_ignored(&self) -> Vec<(ServerId, u64, proto::LogTarget)> {
        self.log_rates()
            .iter_mut()
            .filter_map(|(server, bucket)| {
                bucket
                    .take_ignored()
                    .map(|(n, target)| (*server, n, target))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::logs::MAX_RECEIVED_LINE_BYTES;
    use crate::domain::logs::rate::AGENT_LINES_PER_SEC;
    use proto::{LogLine, LogStream, LogTarget};
    use shared::ids::DeploymentId;

    fn line(target: LogTarget, text: String) -> AgentToControl {
        AgentToControl::LogLine(LogLine {
            target,
            stream: LogStream::Stdout,
            timestamp_ms: 1,
            line: text,
        })
    }

    /// Ordres de sauvegarde (v9) : jamais mis en file pour un agent qui a
    /// negocie 8 (`min_version`), acceptes en 9.
    #[test]
    fn backup_orders_are_not_sent_to_a_v8_agent() {
        let registry = AgentRegistry::new();
        let (old, new) = (
            ServerId(uuid::Uuid::new_v4()),
            ServerId(uuid::Uuid::new_v4()),
        );
        let _old_rx = registry.attach_channel_as(old, 8, None);
        let mut new_rx = registry.attach_channel_as(new, 9, None);
        let order = || proto::ControlToAgent::CancelRun {
            run_id: uuid::Uuid::new_v4(),
        };
        assert_eq!(proto::min_version(&order()), 9);
        assert_eq!(registry.send(old, order()), Err(SendError::Unsupported));
        assert_eq!(registry.send(new, order()), Ok(()));
        assert!(matches!(
            new_rx.try_recv(),
            Ok(proto::ControlToAgent::CancelRun { .. })
        ));
    }

    #[test]
    fn oversized_line_truncated_on_receive() {
        let registry = AgentRegistry::new();
        let mut logs = registry.subscribe_logs();
        let target = LogTarget::Deployment(DeploymentId::new());
        registry.publish(
            ServerId(uuid::Uuid::new_v4()),
            line(target, "é".repeat(1024 * 1024)),
        );
        let Ok((_, AgentToControl::LogLine(got))) = logs.try_recv() else {
            panic!("ligne attendue");
        };
        assert!(got.line.len() <= MAX_RECEIVED_LINE_BYTES);
        assert!(got.line.len() > MAX_RECEIVED_LINE_BYTES - 4);
    }

    #[test]
    fn agent_line_rate_limited() {
        let registry = AgentRegistry::new();
        let mut logs = registry.subscribe_logs();
        let target = LogTarget::Deployment(DeploymentId::new());
        let (flood, quiet) = (
            ServerId(uuid::Uuid::new_v4()),
            ServerId(uuid::Uuid::new_v4()),
        );
        let now = Instant::now();
        let mut from_flood = 0;
        let mut quiet_seen = false;
        let total = 3 * AGENT_LINES_PER_SEC as usize;
        for n in 0..total {
            registry.publish_at(flood, line(target, format!("l{n}")), now);
            while let Ok((server, _)) = logs.try_recv() {
                if server == flood {
                    from_flood += 1;
                }
            }
        }
        // Un autre agent n'est pas touche par l'inondation.
        registry.publish_at(quiet, line(target, "calme".into()), now);
        while let Ok((server, _)) = logs.try_recv() {
            quiet_seen |= server == quiet;
        }
        assert_eq!(from_flood, AGENT_LINES_PER_SEC as usize);
        assert!(quiet_seen);
        assert_eq!(
            registry.take_ignored(),
            vec![(flood, (total - from_flood) as u64, target)]
        );
        assert!(registry.take_ignored().is_empty());
    }
}
