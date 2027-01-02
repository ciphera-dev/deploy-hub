//! Lien QUIC + mTLS vers le plan de controle. Le certificat du plan de
//! controle est verifie contre les seules CA de l'instance (`ca.crt` : une,
//! ou deux pendant une rotation ; aucune racine du systeme, aucune option
//! pour desactiver la verification). Apres chaque (re)connexion : `Hello`,
//! les informations du noeud (`NodeInfo`, en v7 seulement), puis l'etat
//! courant (`State`). Le plan de controle envoie alors ses CA
//! (`ControlToAgent::TrustedCas`), adoptees si le lien reste joignable
//! (voir `Identity::check_trusted`).
//!
//! Garanties de livraison : `State` est un instantane complet (idempotent,
//! renvoye a chaque connexion) ; `DeployProgress` et `LogLine` passent par la
//! file des messages, livres au moins une fois, et peuvent arriver en double
//! apres une coupure : les consommateurs du plan de controle doivent etre
//! idempotents. `Metrics` ne passe pas par cette file : derniere valeur
//! seulement (voir `metrics`), envoyee une fois apres `State` a chaque
//! connexion puis a chaque nouvelle mesure ; rien n'est garde hors connexion.

use std::fmt;
use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use proto::error_code;
use proto::{
    ALPN, AgentState, AgentToControl, ControlToAgent, MIN_PROTO_VERSION, NodeMetrics, NodeRole,
    PROTO_VERSION, codec,
};
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{Connection, ConnectionError, Endpoint, VarInt};
use rustls::RootCertStore;
use shared::ids::ServerId;
use tokio::sync::{mpsc, watch};

use crate::config::{AgentConfig, Identity};
use crate::metrics::Latest;

/// Delai maximal du `Hello` de reponse.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Premier delai avant de se reconnecter ; double a chaque echec.
pub const DEFAULT_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(30);
const KEEP_ALIVE: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT_MS: u32 = 30_000;
const STREAM_RECEIVE_WINDOW: u32 = (codec::MAX_FRAME_LEN + 64 * 1024) as u32;
const RECEIVE_WINDOW: u32 = 8 * 1024 * 1024;
/// Intervalle de verification du certificat de l'agent : passe les deux
/// tiers de sa validite, l'agent se reconnecte et le plan de controle lui
/// en envoie un nouveau (`ControlToAgent::RenewedCertificate`).
pub const RENEW_CHECK: Duration = Duration::from_secs(12 * 3600);

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Etat courant des deploiements, calcule a chaque connexion (voir
/// `reconcile::state_fn`).
pub type StateFn =
    Arc<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = AgentState> + Send>> + Send + Sync>;

/// Fournisseur d'un etat fixe (tests, agent sans etat local).
pub fn fixed_state(state: AgentState) -> StateFn {
    Arc::new(move || {
        let state = state.clone();
        Box::pin(async move { state })
    })
}

#[derive(Debug)]
pub enum LinkError {
    Tls(&'static str),
    Io(std::io::Error),
    Connect(String),
    /// Connexion fermee par le plan de controle (code, raison).
    Closed(u32, String),
    /// Connexion perdue sans fermeture applicative.
    Lost(String),
    /// Le plan de controle parle une autre version du protocole.
    VersionMismatch(u16),
    Protocol(&'static str),
    /// Reconnexion pour le certificat de l'agent (renouvele, ou a
    /// renouveler).
    Renewal(&'static str),
}

impl LinkError {
    /// Erreur qu'une reconnexion ne corrigera pas.
    pub fn is_fatal(&self) -> bool {
        matches!(
            self,
            Self::Tls(_) | Self::VersionMismatch(_) | Self::Closed(error_code::VERSION_MISMATCH, _)
        )
    }
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tls(m) => write!(f, "configuration TLS : {m}"),
            Self::Io(e) => write!(f, "socket UDP : {e}"),
            Self::Connect(m) => write!(f, "connexion impossible : {m}"),
            Self::Closed(code, reason) => {
                write!(f, "fermee par le plan de controle (code {code}) : {reason}")
            }
            Self::Lost(m) => write!(f, "connexion perdue : {m}"),
            Self::VersionMismatch(v) => write!(
                f,
                "le plan de controle parle la version {v} du protocole (agent : {MIN_PROTO_VERSION} a {PROTO_VERSION})"
            ),
            Self::Protocol(m) => write!(f, "protocole : {m}"),
            Self::Renewal(m) => write!(f, "certificat de l'agent : {m}"),
        }
    }
}

impl std::error::Error for LinkError {}

/// Configuration client : CA de l'instance seules, certificat de l'agent,
/// TLS 1.3, ALPN `ciphera/1`. Fournisseur commun (aws-lc-rs,
/// X25519MLKEM768 en tete).
pub fn client_config(identity: &Identity) -> Result<quinn::ClientConfig, LinkError> {
    let provider = Arc::new(shared::tls::provider());
    let mut roots = RootCertStore::empty();
    for ca in &identity.ca {
        roots
            .add(ca.clone())
            .map_err(|_| LinkError::Tls("certificat de la CA refuse"))?;
    }
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| LinkError::Tls("TLS 1.3 indisponible"))?
        .with_root_certificates(roots)
        .with_client_auth_cert(vec![identity.cert.clone()], identity.key.clone_key())
        .map_err(|_| LinkError::Tls("certificat ou cle de l'agent refuses"))?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let quic =
        QuicClientConfig::try_from(tls).map_err(|_| LinkError::Tls("suite TLS 1.3 absente"))?;
    // Le plan de controle n'ouvre aucun flux vers l'agent ; fenetres bornees
    // (une trame maximale tient dans celle d'un flux) ; keep-alive bien en
    // dessous du delai d'inactivite des deux cotes (30 s).
    let mut transport = quinn::TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(VarInt::from_u32(0))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .stream_receive_window(VarInt::from_u32(STREAM_RECEIVE_WINDOW))
        .receive_window(VarInt::from_u32(RECEIVE_WINDOW))
        .max_idle_timeout(Some(VarInt::from_u32(IDLE_TIMEOUT_MS).into()))
        .keep_alive_interval(Some(KEEP_ALIVE));
    let mut config = quinn::ClientConfig::new(Arc::new(quic));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// Socket UDP locale (port ephemere) de la meme famille que `remote`.
pub fn client_endpoint(remote: SocketAddr) -> std::io::Result<Endpoint> {
    let local: SocketAddr = if remote.is_ipv4() {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    } else {
        (Ipv6Addr::UNSPECIFIED, 0).into()
    };
    Endpoint::client(local)
}

/// Agent connecte (ou cherchant a se connecter) au plan de controle.
pub struct Agent {
    pub endpoint: Endpoint,
    /// Reconstruite apres un renouvellement du certificat.
    client: Mutex<quinn::ClientConfig>,
    identity: Mutex<Identity>,
    /// Dossier de l'identite (`agent.crt` renouvele y est ecrit).
    dir: PathBuf,
    control_addr: SocketAddr,
    server_name: String,
    agent_id: ServerId,
    state: StateFn,
    /// Derniere mesure des metriques (voir `metrics`), si fournie.
    metrics: Option<Latest>,
    /// Premier delai de reconnexion.
    pub retry: Duration,
    /// Version du protocole negociee a la derniere connexion (0 : jamais
    /// connecte).
    version: AtomicU16,
    /// Role annonce dans `NodeInfo`.
    role: NodeRole,
    /// Appele a la fin de chaque session etablie (lien coupe, renouvellement,
    /// arret) : les travaux lies a la session (sauvegardes) sont annules.
    session_end: Option<SessionEnd>,
}

/// Rappel de fin de session (voir [`Agent::with_session_end`]).
pub type SessionEnd = Arc<dyn Fn() + Send + Sync>;

impl Agent {
    /// Version du protocole negociee a la derniere connexion etablie, ou
    /// `None` avant la premiere : un message de la v7 (`NodeInfo`) ne part
    /// que si elle vaut au moins 7.
    pub fn negotiated_version(&self) -> Option<u16> {
        match self.version.load(Ordering::Relaxed) {
            0 => None,
            v => Some(v),
        }
    }

    pub fn new(cfg: &AgentConfig, identity: &Identity, state: StateFn) -> Result<Self, LinkError> {
        Ok(Self {
            endpoint: client_endpoint(cfg.control_addr).map_err(LinkError::Io)?,
            client: Mutex::new(client_config(identity)?),
            identity: Mutex::new(identity.duplicate()),
            dir: cfg.dir.clone(),
            control_addr: cfg.control_addr,
            server_name: cfg.server_name.clone(),
            agent_id: identity.agent_id,
            state,
            metrics: None,
            retry: DEFAULT_RETRY,
            version: AtomicU16::new(0),
            role: cfg.role,
            session_end: None,
        })
    }

    /// Envoie aussi les metriques : la derniere mesure apres `State` a chaque
    /// connexion, puis chaque nouvelle mesure tant que le lien tient.
    pub fn with_metrics(mut self, latest: Latest) -> Self {
        self.metrics = Some(latest);
        self
    }

    /// Appelle `end` a la fin de chaque session etablie : le plan de
    /// controle clot a la reconnexion les travaux de l'ancienne session, et
    /// l'agent ne doit pas les poursuivre (ni rester `BUSY`).
    pub fn with_session_end(mut self, end: SessionEnd) -> Self {
        self.session_end = Some(end);
        self
    }

    /// Se connecte et se reconnecte jusqu'a une erreur fatale, ou jusqu'a la
    /// fermeture de `inbox` (arret demande, `Ok`). Les messages de `outbox`
    /// attendent la connexion suivante en cas de coupure ; un message dont
    /// l'ecriture a echoue est renvoye en premier a la connexion suivante
    /// (livraison au moins une fois).
    pub async fn run(
        &self,
        inbox: mpsc::Sender<ControlToAgent>,
        mut outbox: mpsc::Receiver<AgentToControl>,
    ) -> Result<(), LinkError> {
        let mut delay = self.retry;
        let mut pending = None;
        loop {
            let mut established = false;
            let result = self
                .session(&inbox, &mut outbox, &mut pending, &mut established)
                .await;
            session_ended(established, self.session_end.as_ref());
            match result {
                Ok(()) => return Ok(()),
                Err(e) if e.is_fatal() => return Err(e),
                Err(e) => tracing::warn!("lien avec le plan de controle : {e}"),
            }
            if established {
                delay = self.retry;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(MAX_RETRY.max(self.retry));
        }
    }

    async fn session(
        &self,
        inbox: &mpsc::Sender<ControlToAgent>,
        outbox: &mut mpsc::Receiver<AgentToControl>,
        pending: &mut Option<AgentToControl>,
        established: &mut bool,
    ) -> Result<(), LinkError> {
        let client = self
            .client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let conn = self
            .endpoint
            .connect_with(client, self.control_addr, &self.server_name)
            .map_err(|e| LinkError::Connect(e.to_string()))?
            .await
            .map_err(|e| connection_error(&e))?;
        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| connection_error(&e))?;
        codec::write_frame(
            &mut send,
            &AgentToControl::Hello {
                version: PROTO_VERSION,
                agent_id: self.agent_id,
            },
        )
        .await
        .map_err(|_| closed(&conn))?;

        let reply = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            codec::read_frame::<_, ControlToAgent>(&mut recv),
        )
        .await;
        match reply {
            Ok(Ok(Some(ControlToAgent::Hello { version }))) if hello_accepted(version) => {
                self.version.store(version, Ordering::Relaxed);
            }
            Ok(Ok(Some(ControlToAgent::Hello { version }))) => {
                let _ = codec::write_frame(
                    &mut send,
                    &AgentToControl::Error {
                        code: error_code::VERSION_MISMATCH,
                        message: format!("version {version} non prise en charge"),
                    },
                )
                .await;
                close(&conn, error_code::VERSION_MISMATCH, "version du protocole");
                return Err(LinkError::VersionMismatch(version));
            }
            Ok(Ok(Some(_))) => {
                close(&conn, error_code::PROTOCOL, "Hello attendu");
                return Err(LinkError::Protocol("Hello attendu"));
            }
            Ok(Ok(None) | Err(_)) => return Err(closed(&conn)),
            Err(_) => {
                close(&conn, error_code::PROTOCOL, "Hello attendu");
                return Err(LinkError::Protocol("pas de Hello du plan de controle"));
            }
        }
        *established = true;
        tracing::info!("connecte au plan de controle ({})", self.control_addr);

        // Informations du noeud, une fois par connexion, juste apres le
        // `Hello` : seulement si le plan de controle parle la v7 (un plan de
        // controle v6 ne connait pas ce message).
        if sends_node_info(self.negotiated_version()) {
            let info = crate::config::node_info(self.role);
            codec::write_frame(&mut send, &AgentToControl::NodeInfo(info))
                .await
                .map_err(|_| closed(&conn))?;
        }

        let state = (self.state)().await;
        codec::write_frame(&mut send, &AgentToControl::State(state))
            .await
            .map_err(|_| closed(&conn))?;
        if let Some(msg) = pending.take()
            && codec::write_frame(&mut send, &msg).await.is_err()
        {
            *pending = Some(msg);
            return Err(closed(&conn));
        }
        // Derniere mesure, une seule fois, meme apres une longue coupure.
        // Une ecriture ratee ne la remet pas en attente : la prochaine
        // connexion enverra la plus recente.
        let mut metrics = self.metrics.clone();
        let latest = metrics
            .as_mut()
            .and_then(|rx| rx.borrow_and_update().clone());
        if let Some(m) = latest {
            codec::write_frame(&mut send, &AgentToControl::Metrics(m))
                .await
                .map_err(|_| closed(&conn))?;
        }

        // Lecture dans une tache a part : read_frame n'est pas annulable sans
        // perte, il ne doit pas etre mis en concurrence dans un select.
        let forward = inbox.clone();
        // Certificat renouvele et CA de confiance : traites ici (fichiers,
        // configuration TLS), dans l'ordre de reception (les CA arrivent
        // avant un certificat emis par une nouvelle CA).
        let link_leaf = peer_leaf(&conn);
        let (renewed_tx, mut renewed_rx) = mpsc::channel::<IdentityUpdate>(4);
        let mut reader = tokio::spawn(async move {
            loop {
                match codec::read_frame::<_, ControlToAgent>(&mut recv).await {
                    Ok(Some(ControlToAgent::RenewedCertificate { cert_pem })) => {
                        let _ = renewed_tx.try_send(IdentityUpdate::Certificate(cert_pem));
                    }
                    Ok(Some(ControlToAgent::TrustedCas { ca_pem })) => {
                        let _ = renewed_tx.try_send(IdentityUpdate::Cas(ca_pem));
                    }
                    Ok(Some(msg)) => {
                        // Hors limites : jamais execute. Les ordres qui
                        // attendent une reponse passent quand meme, pour
                        // recevoir leur refus (`answered_when_invalid`) ;
                        // tout autre ordre est ignore.
                        if let Err(e) = msg.validate() {
                            tracing::warn!("ordre hors limites : {e}");
                            if !answered_when_invalid(&msg) {
                                continue;
                            }
                        }
                        if forward.send(msg).await.is_err() {
                            return true; // arret demande
                        }
                    }
                    Ok(None) | Err(_) => return false,
                }
            }
        });
        let check = tokio::time::sleep(RENEW_CHECK);
        tokio::pin!(check);
        let mut outbox_open = true;
        let result = loop {
            tokio::select! {
                Some(update) = renewed_rx.recv() => match update {
                    IdentityUpdate::Certificate(cert_pem) => match self.install_certificate(&cert_pem) {
                        Ok(()) => {
                            tracing::info!("certificat de l'agent renouvele : reconnexion");
                            close(&conn, error_code::NONE, "certificat renouvele");
                            break Err(LinkError::Renewal("renouvele, reconnexion"));
                        }
                        Err(e) => tracing::error!("certificat renouvele refuse : {e}"),
                    },
                    IdentityUpdate::Cas(ca_pem) => match self.install_cas(&ca_pem, link_leaf.as_deref()) {
                        Ok(true) => tracing::info!(
                            "CA de l'instance mises a jour ({})",
                            crate::config::CA_FILE
                        ),
                        Ok(false) => {}
                        Err(e) => tracing::error!("CA de l'instance refusees : {e}"),
                    },
                },
                () = &mut check => {
                    if self.renewal_due() {
                        // Le plan de controle renouvelle a la connexion. Un
                        // renouvellement reussi remplace le certificat : ce
                        // message ne revient que si le renouvellement echoue.
                        let left = self
                            .identity
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .days_left(now_unix());
                        tracing::warn!(
                            "certificat de l'agent a renouveler (expire dans {} jour(s)) : \
                             reconnexion pour le renouvellement ; s'il expire, \
                             `ciphera admin renew-certs` sur le serveur",
                            left.map_or_else(|| "?".to_string(), |d| d.to_string())
                        );
                        close(&conn, error_code::NONE, "certificat a renouveler");
                        break Err(LinkError::Renewal("a renouveler, reconnexion"));
                    }
                    check.as_mut().reset(tokio::time::Instant::now() + RENEW_CHECK);
                }
                stopped = &mut reader => {
                    break match stopped {
                        Ok(true) => {
                            close(&conn, error_code::NONE, "arret de l'agent");
                            Ok(())
                        }
                        _ => Err(closed(&conn)),
                    };
                }
                out = outbox.recv(), if outbox_open => match out {
                    Some(msg) => {
                        if codec::write_frame(&mut send, &msg).await.is_err() {
                            *pending = Some(msg);
                            break Err(closed(&conn));
                        }
                    }
                    None => outbox_open = false,
                },
                m = next_metrics(&mut metrics) => {
                    if codec::write_frame(&mut send, &AgentToControl::Metrics(m)).await.is_err() {
                        break Err(closed(&conn));
                    }
                }
            }
        };
        reader.abort();
        result
    }

    fn renewal_due(&self) -> bool {
        self.identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .renewal_due(now_unix())
    }

    /// Verifie les CA envoyees par le plan de controle, les garde (`ca.crt`
    /// remplace atomiquement) puis reconstruit la configuration TLS : la
    /// connexion suivante verifie le lien avec elles. Vrai si elles ont
    /// change.
    fn install_cas(&self, ca_pem: &str, link_leaf: Option<&[u8]>) -> Result<bool, String> {
        let link_leaf = link_leaf.ok_or("certificat du lien inconnu")?;
        let mut identity = self.identity.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(cas) = identity.check_trusted(ca_pem, link_leaf)? else {
            return Ok(false);
        };
        // Configuration TLS construite avant d'ecrire `ca.crt` : un jeu que
        // rustls refuse ne remplace rien.
        let previous = identity.set_cas(cas);
        let client = match client_config(&identity) {
            Ok(c) => c,
            Err(e) => {
                identity.set_cas(previous);
                return Err(e.to_string());
            }
        };
        if let Err(e) =
            crate::config::replace_file(&self.dir, crate::config::CA_FILE, ca_pem.as_bytes())
        {
            identity.set_cas(previous);
            return Err(format!("ecriture de {} : {e}", crate::config::CA_FILE));
        }
        *self.client.lock().unwrap_or_else(PoisonError::into_inner) = client;
        Ok(true)
    }

    /// Verifie le certificat renouvele, le garde (`agent.crt` remplace
    /// atomiquement) puis reconstruit la configuration TLS : la connexion
    /// suivante le presente.
    fn install_certificate(&self, cert_pem: &str) -> Result<(), String> {
        let mut identity = self.identity.lock().unwrap_or_else(PoisonError::into_inner);
        let cert = identity.check_renewed(cert_pem, now_unix())?;
        crate::config::replace_cert_file(&self.dir, cert_pem.as_bytes())
            .map_err(|e| format!("ecriture de {} : {e}", crate::config::CERT_FILE))?;
        identity.set_cert(cert);
        let client = client_config(&identity).map_err(|e| e.to_string())?;
        *self.client.lock().unwrap_or_else(PoisonError::into_inner) = client;
        Ok(())
    }
}

/// Mise a jour de l'identite recue sur le lien.
enum IdentityUpdate {
    /// `ControlToAgent::RenewedCertificate`.
    Certificate(String),
    /// `ControlToAgent::TrustedCas`.
    Cas(String),
}

/// Certificat (DER) presente par le plan de controle sur cette connexion.
fn peer_leaf(conn: &Connection) -> Option<Vec<u8>> {
    conn.peer_identity()?
        .downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
        .ok()?
        .first()
        .map(|c| c.to_vec())
}

/// Prochaine mesure (en attente indefinie sans metriques). Annulable sans
/// perte : `watch::Receiver::changed` l'est.
/// Fin d'une session : le rappel n'est appele que si la session a ete
/// etablie (une connexion refusee n'a lance aucun travail).
fn session_ended(established: bool, end: Option<&SessionEnd>) {
    if established && let Some(end) = end {
        end();
    }
}

async fn next_metrics(rx: &mut Option<watch::Receiver<Option<NodeMetrics>>>) -> NodeMetrics {
    let Some(rx) = rx else {
        return std::future::pending().await;
    };
    loop {
        if rx.changed().await.is_err() {
            return std::future::pending().await;
        }
        if let Some(m) = rx.borrow_and_update().clone() {
            return m;
        }
    }
}

/// Ordre transmis meme hors limites, pour que l'agent y reponde par un refus
/// (jamais execute) : sans reponse, le plan de controle l'attendrait ou le
/// renverrait sans fin. Actions serveur (`server_op::reply`), et ordres des
/// bases (`database::refusal`) : `EnsureDatabase` (base sinon `creating`
/// pour toujours) et `DatabaseOp` (operation rejouee sans fin). Sauvegardes
/// et restaurations (`backup::refusal`) : `StartBackup` et `StartRestore`
/// (travail sinon attendu jusqu'au delai de blocage de 30 min).
pub fn answered_when_invalid(msg: &ControlToAgent) -> bool {
    matches!(
        msg,
        ControlToAgent::ServerOp { .. }
            | ControlToAgent::SignedServerOp { .. }
            | ControlToAgent::EnsureDatabase(_)
            | ControlToAgent::DatabaseOp { .. }
            | ControlToAgent::StartBackup(_)
            | ControlToAgent::StartRestore(_)
    )
}

/// Version de la reponse `Hello` du plan de controle que l'agent sait
/// parler : `[MIN_PROTO_VERSION, PROTO_VERSION]` (le plan de controle
/// repond avec la plus basse des deux versions).
fn hello_accepted(version: u16) -> bool {
    (MIN_PROTO_VERSION..=PROTO_VERSION).contains(&version)
}

/// `NodeInfo` n'est envoye qu'en version negociee 7 ou plus.
fn sends_node_info(negotiated: Option<u16>) -> bool {
    negotiated.is_some_and(|v| v >= 7)
}

fn close(conn: &Connection, code: u32, reason: &str) {
    conn.close(VarInt::from_u32(code), reason.as_bytes());
}

fn closed(conn: &Connection) -> LinkError {
    match conn.close_reason() {
        Some(e) => connection_error(&e),
        None => LinkError::Lost("flux interrompu".into()),
    }
}

fn connection_error(e: &ConnectionError) -> LinkError {
    match e {
        ConnectionError::ApplicationClosed(close) => {
            let code = u32::try_from(close.error_code.into_inner()).unwrap_or(u32::MAX);
            LinkError::Closed(code, String::from_utf8_lossy(&close.reason).into_owned())
        }
        other => LinkError::Lost(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_reply_accepted_within_supported_versions() {
        assert!(!hello_accepted(proto::MIN_PROTO_VERSION - 1));
        assert!(hello_accepted(proto::MIN_PROTO_VERSION));
        assert!(hello_accepted(6));
        assert!(hello_accepted(PROTO_VERSION));
        assert!(!hello_accepted(PROTO_VERSION + 1));
    }

    #[test]
    fn node_info_only_from_version_7() {
        assert!(!sends_node_info(None));
        assert!(!sends_node_info(Some(6)));
        assert!(sends_node_info(Some(7)));
        assert!(sends_node_info(Some(PROTO_VERSION)));
    }

    #[test]
    fn session_end_called_only_after_an_established_session() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let end: SessionEnd = Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        session_ended(false, Some(&end));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        session_ended(true, Some(&end));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        session_ended(true, None);
    }

    #[test]
    fn version_mismatch_stays_fatal() {
        assert!(LinkError::VersionMismatch(5).is_fatal());
        assert!(LinkError::Closed(error_code::VERSION_MISMATCH, String::new()).is_fatal());
    }
}
