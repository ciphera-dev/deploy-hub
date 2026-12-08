//! Ecoute QUIC des agents. Un agent n'est accepte que si :
//! 1. son certificat client chaine vers la CA de l'instance (seules racines :
//!    `ca/ca.crt` et, pendant une rotation de la CA, `ca/ca-next.crt` ;
//!    certificat client obligatoire, verifie par rustls) ;
//! 2. ce certificat porte un SAN `urn:ciphera:agent:<id>` ;
//! 3. son empreinte correspond a une ligne `servers` non revoquee de cet id ;
//! 4. son `Hello` annonce une version du protocole au moins egale a
//!    `MIN_PROTO_VERSION` (version negociee : la plus basse des deux,
//!    gardee par le registre) et le meme id ;
//! 5. l'autorisation (3) est relue juste apres l'inscription dans le
//!    registre : une revocation qui tombe entre le premier controle et
//!    l'inscription est vue ici (voir `AgentRegistry::disconnect`).
//!
//! Sinon la connexion est fermee avec un code de `proto::error_code`. Un
//! agent deja connecte dont le serveur est revoque ensuite est deconnecte
//! en quelques secondes ([`watch_revocations`]).
//!
//! A chaque connexion (avec le dossier de configuration, voir
//! [`serve_with_renewal`]), l'agent recoit les CA de confiance
//! (`ControlToAgent::TrustedCas`) et la CA emettrice de son certificat est
//! notee (`servers.cert_issuer_fingerprint`, suivi de la rotation). Quand
//! les CA de confiance changent sur disque (`ciphera admin rotate-ca`), le
//! lien est recharge et les agents reconnectes ([`apply_trust_change`]).
//!
//! Suivi en base (`servers`) : a la connexion, adresse distante (forme
//! canonique), version negociee et `last_seen_at` (et remise a `NULL` des
//! colonnes de `NodeInfo`, qu'un agent v7 remplit aussitot) ; a la reception
//! de `NodeInfo` (v7, une fois par connexion, sinon fermeture `PROTOCOL`),
//! les informations du noeud, qui ne sont pas diffusees aux abonnes du
//! registre ; a la deconnexion, `last_seen_at`. Chaque ecriture est sautee
//! si la connexion a deja ete remplacee par une plus recente du meme agent
//! (elle ecraserait l'etat de la vivante).
//!
//! `last_seen_at` est « derniere connexion ou deconnexion observee », pas un
//! battement de coeur : il n'est pas mis a jour si le service s'arrete
//! brutalement (les taches de connexion tombent avec le runtime). Le statut
//! en ligne se lit sur `AgentRegistry::is_connected`, jamais sur
//! `last_seen_at`.
//!
//! Livraison : `State` est un instantane complet de l'agent, renvoye a
//! chaque connexion (idempotent) ; `DeployProgress` et `LogLine` sont livres
//! au moins une fois (doublon possible apres une coupure) : les abonnes du
//! registre doivent les traiter de facon idempotente. `Metrics` : derniere
//! mesure seulement (une apres `State` a chaque connexion, puis une par
//! mesure) ; une mesure peut manquer ou, rarement, etre repetee.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use proto::{
    ALPN, AgentToControl, ControlToAgent, MIN_PROTO_VERSION, PROTO_VERSION, codec, error_code,
};
use quinn::crypto::rustls::QuicServerConfig;
use quinn::{Connection, Endpoint, Incoming, VarInt};
use rustls::RootCertStore;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use shared::ids::ServerId;
use sqlx::PgPool;
use zeroize::Zeroizing;

use super::certs;
use super::ops;
use super::registry::AgentRegistry;
use super::servers;

/// Certificat CA de l'instance, relatif au dossier de configuration.
pub const CA_CRT: &str = "ca/ca.crt";
/// Certificat de la CA suivante, present seulement pendant une rotation de
/// la CA (`ciphera admin rotate-ca`).
pub const CA_NEXT_CRT: &str = "ca/ca-next.crt";
/// Certificat serveur du lien QUIC (emis par la CA de l'instance).
pub const LINK_CRT: &str = "tls/link.crt";
pub const LINK_KEY: &str = "tls/link.key";

use super::admission::{Admission, ConnectionPermit, HandshakePermit};
pub use super::admission::{HANDSHAKE_TIMEOUT, LinkLimits, MAX_CONNECTIONS};

/// Materiel TLS du lien (PEM).
pub struct LinkTls {
    /// CA de confiance : une ou plusieurs (rotation), a la suite.
    pub ca_cert_pem: String,
    pub cert_pem: String,
    pub key_pem: Zeroizing<String>,
}

impl fmt::Debug for LinkTls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkTls").finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct TlsError(&'static str);

impl fmt::Display for TlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TLS du lien agents : {}", self.0)
    }
}

impl std::error::Error for TlsError {}

impl LinkTls {
    /// Lit les CA de confiance ([`TrustedCas`]), `tls/link.crt` et
    /// `tls/link.key` (ecrits par `ciphera init`).
    pub fn load(config_dir: &Path) -> std::io::Result<Self> {
        let read = |rel: &str| std::fs::read_to_string(config_dir.join(rel));
        Ok(Self {
            ca_cert_pem: TrustedCas::load(config_dir)?.pem(),
            cert_pem: read(LINK_CRT)?,
            key_pem: Zeroizing::new(read(LINK_KEY)?),
        })
    }
}

/// CA de confiance du lien, lues sur disque : `ca/ca.crt` (courante) et,
/// pendant une rotation, `ca/ca-next.crt` (suivante, qui signe les
/// nouveaux certificats d'agent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedCas {
    current_pem: String,
    current: Vec<u8>,
    next: Option<(String, Vec<u8>)>,
}

impl TrustedCas {
    /// `ca/ca.crt` (obligatoire) et `ca/ca-next.crt` (s'il existe ; ignore
    /// s'il est identique a la courante : fin de rotation interrompue).
    pub fn load(config_dir: &Path) -> io::Result<Self> {
        let read = |rel: &str| -> io::Result<(String, Vec<u8>)> {
            let pem = std::fs::read_to_string(config_dir.join(rel))?;
            let der = pki::der_from_pem(&pem)
                .ok_or_else(|| io::Error::other(format!("{rel} illisible")))?;
            Ok((pem, der))
        };
        let (current_pem, current) = read(CA_CRT)?;
        let next = match read(CA_NEXT_CRT) {
            Ok((_, der)) if der == current => None,
            Ok(next) => Some(next),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(Self {
            current_pem,
            current,
            next,
        })
    }

    /// CA courante (DER).
    pub fn current(&self) -> &[u8] {
        &self.current
    }

    /// CA suivante (DER), pendant une rotation.
    pub fn next(&self) -> Option<&[u8]> {
        self.next.as_ref().map(|(_, der)| der.as_slice())
    }

    /// CA qui signe les certificats d'agent : la suivante pendant une
    /// rotation, sinon la courante.
    pub fn active(&self) -> &[u8] {
        self.next().unwrap_or(&self.current)
    }

    /// Toutes les CA de confiance (DER), courante d'abord.
    pub fn ders(&self) -> Vec<Vec<u8>> {
        let mut out = vec![self.current.clone()];
        out.extend(self.next().map(<[u8]>::to_vec));
        out
    }

    /// Toutes les CA de confiance (PEM a la suite), courante d'abord.
    pub fn pem(&self) -> String {
        let mut out = self.current_pem.clone();
        if let Some((pem, _)) = &self.next {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(pem);
        }
        out
    }

    /// CA de confiance qui a emis le certificat DER `leaf`.
    pub fn issuer_of(&self, leaf: &[u8]) -> Option<&[u8]> {
        [Some(self.current.as_slice()), self.next()]
            .into_iter()
            .flatten()
            .find(|ca| pki::issued_by(ca, leaf))
    }

    /// Empreinte du jeu (change au debut et a la fin d'une rotation).
    pub fn fingerprint(&self) -> String {
        pki::fingerprint_sha256(&self.ders().concat())
    }
}

/// Configuration serveur : TLS 1.3, ALPN `ciphera/1`, certificat client
/// obligatoire et verifie contre les seules CA de l'instance
/// (`tls.ca_cert_pem`). Fournisseur commun (aws-lc-rs, X25519MLKEM768 en
/// tete).
pub fn server_config(tls: &LinkTls) -> Result<quinn::ServerConfig, TlsError> {
    let provider = Arc::new(shared::tls::provider());
    let cas = CertificateDer::pem_slice_iter(tls.ca_cert_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| TlsError("certificat de la CA illisible"))?;
    if cas.is_empty() {
        return Err(TlsError("certificat de la CA illisible"));
    }
    let mut roots = RootCertStore::empty();
    for ca in cas {
        roots
            .add(ca)
            .map_err(|_| TlsError("certificat de la CA refuse"))?;
    }
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|_| TlsError("verificateur des certificats clients"))?;
    let cert = CertificateDer::from_pem_slice(tls.cert_pem.as_bytes())
        .map_err(|_| TlsError("certificat du lien illisible"))?;
    let key = PrivateKeyDer::from_pem_slice(tls.key_pem.as_bytes())
        .map_err(|_| TlsError("cle du lien illisible"))?;
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| TlsError("TLS 1.3 indisponible"))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![cert], key)
        .map_err(|_| TlsError("certificat ou cle du lien refuses"))?;
    config.alpn_protocols = vec![ALPN.to_vec()];
    let quic = QuicServerConfig::try_from(config).map_err(|_| TlsError("suite TLS 1.3 absente"))?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(quic));
    server.transport_config(Arc::new(transport_config()));
    Ok(server)
}

/// Limites QUIC du lien : un seul flux bidirectionnel ouvert par l'agent,
/// aucun flux unidirectionnel, fenetres de reception bornees (une trame
/// maximale tient dans la fenetre d'un flux), deconnexion apres 30 s sans
/// trafic (l'agent envoie un keep-alive toutes les 10 s).
pub fn transport_config() -> quinn::TransportConfig {
    let mut transport = quinn::TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(VarInt::from_u32(1))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .stream_receive_window(VarInt::from_u32(STREAM_RECEIVE_WINDOW))
        .receive_window(VarInt::from_u32(RECEIVE_WINDOW))
        .max_idle_timeout(Some(VarInt::from_u32(IDLE_TIMEOUT_MS).into()));
    transport
}

/// Fenetre d'un flux : une trame maximale (prefixe compris) et un peu de marge.
const STREAM_RECEIVE_WINDOW: u32 = (codec::MAX_FRAME_LEN + 64 * 1024) as u32;
/// Fenetre de la connexion entiere.
const RECEIVE_WINDOW: u32 = 8 * 1024 * 1024;
const IDLE_TIMEOUT_MS: u32 = 30_000;

/// Intervalle de verification des agents connectes revoques (voir
/// [`watch_revocations`]).
pub const REVOCATION_CHECK_EVERY: Duration = Duration::from_secs(5);

/// Socket UDP d'ecoute du lien.
pub fn bind(addr: SocketAddr, config: quinn::ServerConfig) -> std::io::Result<Endpoint> {
    Endpoint::server(config, addr)
}

/// Ouvre une ecoute par adresse de `listeners` (voir
/// `shared::config::agent_link_listeners`), toutes sur le meme port : si
/// celui-ci vaut 0, le port choisi par le noyau pour la premiere est repris
/// pour les suivantes. Une ecoute facultative qui echoue est sautee
/// (`AddrInUse` attendu quand `::` couvre deja la boucle locale IPv4).
pub fn bind_listeners(
    listeners: &[shared::config::AgentLinkListen],
    config: &quinn::ServerConfig,
) -> io::Result<Vec<Endpoint>> {
    let mut endpoints: Vec<Endpoint> = Vec::new();
    let mut port = None;
    for listen in listeners {
        let mut addr = listen.addr;
        if let Some(port) = port {
            addr.set_port(port);
        }
        match bind(addr, config.clone()) {
            Ok(endpoint) => {
                port.get_or_insert(endpoint.local_addr()?.port());
                endpoints.push(endpoint);
            }
            Err(e) if !listen.required => {
                if e.kind() == io::ErrorKind::AddrInUse {
                    tracing::info!("lien agents : {addr} deja couverte par une autre ecoute");
                } else {
                    tracing::warn!("lien agents : ecoute facultative {addr} impossible : {e}");
                }
            }
            Err(e) => {
                for endpoint in &endpoints {
                    endpoint.close(0u32.into(), b"");
                }
                return Err(io::Error::new(
                    e.kind(),
                    format!("ecoute UDP {addr} du lien agents impossible : {e}"),
                ));
            }
        }
    }
    Ok(endpoints)
}

/// Accepte les agents jusqu'a la fermeture de `endpoint`, avec les limites
/// par defaut (voir [`serve_endpoints`]).
pub async fn serve(endpoint: Endpoint, registry: AgentRegistry, db: PgPool) {
    serve_with_renewal(endpoint, registry, db, None).await;
}

/// Comme [`serve`] ; avec `renewals`, le certificat d'un agent qui a passe
/// les deux tiers de sa validite est demande au signataire root a sa
/// connexion, puis envoye a l'agent des que la reponse arrive (voir
/// `agents::certs::Renewals`).
pub async fn serve_with_renewal(
    endpoint: Endpoint,
    registry: AgentRegistry,
    db: PgPool,
    renewals: Option<Arc<certs::Renewals>>,
) {
    serve_endpoints(
        vec![endpoint],
        registry,
        db,
        renewals,
        LinkLimits::default(),
    )
    .await;
}

/// Accepte les agents sur toutes les ecoutes jusqu'a leur fermeture, avec
/// un seul registre et un seul budget (`admission`). Une adresse non encore
/// validee recoit d'abord un paquet Retry (validation d'adresse QUIC, jeton
/// derive de la cle aleatoire tiree en memoire par
/// `quinn::ServerConfig::with_crypto` au demarrage) : aucune place n'est
/// prise pour elle. Ensuite une place de poignee de main est exigee
/// (budget total, par source, ou de la boucle locale), gardee au plus
/// `limits.handshake_timeout` jusqu'a l'authentification mTLS ; refus
/// sinon, avant la poignee de main. Les refus avant authentification ne
/// sont journalises qu'en `debug` (n'importe qui peut les provoquer).
pub async fn serve_endpoints(
    endpoints: Vec<Endpoint>,
    registry: AgentRegistry,
    db: PgPool,
    renewals: Option<Arc<certs::Renewals>>,
    limits: LinkLimits,
) {
    if let Some(renewals) = &renewals {
        tokio::spawn(deliver_renewals(renewals.clone(), registry.clone()));
    }
    let admission = Admission::new(limits);
    let mut accepts = tokio::task::JoinSet::new();
    for endpoint in endpoints {
        accepts.spawn(accept_loop(
            endpoint,
            admission.clone(),
            registry.clone(),
            db.clone(),
            renewals.clone(),
        ));
    }
    while accepts.join_next().await.is_some() {}
}

async fn accept_loop(
    endpoint: Endpoint,
    admission: Arc<Admission>,
    registry: AgentRegistry,
    db: PgPool,
    renewals: Option<Arc<certs::Renewals>>,
) {
    while let Some(incoming) = endpoint.accept().await {
        if !incoming.remote_address_validated() {
            // Le client repond avec le jeton recu ; une adresse usurpee ne
            // le recoit jamais.
            if let Err(e) = incoming.retry() {
                e.into_incoming().ignore();
            }
            continue;
        }
        let remote = incoming.remote_address();
        let Some(permit) = admission.try_handshake(remote.ip()) else {
            tracing::debug!("lien agents : {remote} refuse, trop de poignees de main en cours");
            incoming.refuse();
            continue;
        };
        let admission = admission.clone();
        let registry = registry.clone();
        let db = db.clone();
        let renewals = renewals.clone();
        tokio::spawn(async move {
            handle(
                incoming,
                permit,
                &admission,
                &registry,
                &db,
                renewals.as_deref(),
            )
            .await;
        });
    }
}

/// Toutes les [`certs::RESPONSE_POLL`] : certificats d'agents signes par le
/// signataire root envoyes aux agents connectes
/// (`ControlToAgent::RenewedCertificate`).
async fn deliver_renewals(renewals: Arc<certs::Renewals>, registry: AgentRegistry) {
    let mut tick = tokio::time::interval(certs::RESPONSE_POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let connected = registry.connected();
        for (id, cert_pem) in renewals.agent_responses(certs::now_unix(), &connected) {
            match registry.send(id, ControlToAgent::RenewedCertificate { cert_pem }) {
                Ok(()) => tracing::info!("lien agents : agent {id}, certificat renouvele envoye"),
                Err(e) => {
                    tracing::warn!("lien agents : certificat renouvele non envoye a {id} : {e}")
                }
            }
        }
    }
}

/// Ferme la connexion des agents connectes dont le serveur est revoque
/// (`servers.revoked_at` pose, par exemple par `ciphera admin
/// revoke-agent`, depuis un autre processus). Renvoie les serveurs
/// deconnectes.
pub async fn disconnect_revoked(
    db: &PgPool,
    registry: &AgentRegistry,
) -> Result<Vec<ServerId>, sqlx::Error> {
    let connected = registry.connected();
    if connected.is_empty() {
        return Ok(Vec::new());
    }
    let revoked: Vec<ServerId> =
        sqlx::query_scalar("SELECT id FROM servers WHERE revoked_at IS NOT NULL")
            .fetch_all(db)
            .await?;
    let mut closed = Vec::new();
    for id in connected {
        if revoked.contains(&id) {
            registry.disconnect(id);
            tracing::warn!("lien agents : agent {id} revoque, deconnecte");
            closed.push(id);
        }
    }
    Ok(closed)
}

/// Toutes les [`REVOCATION_CHECK_EVERY`] : [`disconnect_revoked`]. Une
/// revocation posee hors du service est appliquee en quelques secondes ;
/// la reconnexion est refusee a la poignee de main ([`authenticate`]).
pub async fn watch_revocations(db: PgPool, registry: AgentRegistry) {
    let mut tick = tokio::time::interval(REVOCATION_CHECK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(e) = disconnect_revoked(&db, &registry).await {
            tracing::warn!("lien agents : revocations non relues : {e}");
        }
    }
}

/// Recharge le lien a chaud : CA de confiance et certificat du lien relus
/// sur disque. Les connexions en cours gardent l'ancienne configuration.
pub fn reload_link(endpoint: &Endpoint, config_dir: &Path) -> Result<(), String> {
    let tls = LinkTls::load(config_dir).map_err(|e| e.to_string())?;
    let server = server_config(&tls).map_err(|e| e.to_string())?;
    endpoint.set_server_config(Some(server));
    Ok(())
}

/// Suivi des CA de confiance sur disque (debut et fin d'une rotation de la
/// CA, `ciphera admin rotate-ca`).
#[derive(Debug)]
pub struct TrustWatch {
    config_dir: std::path::PathBuf,
    last: Option<String>,
}

impl TrustWatch {
    /// Etat actuel pris comme reference.
    pub fn new(config_dir: &Path) -> Self {
        Self {
            config_dir: config_dir.to_path_buf(),
            last: TrustedCas::load(config_dir).ok().map(|t| t.fingerprint()),
        }
    }

    /// Vrai si les CA de confiance ont change depuis le dernier appel (un
    /// jeu illisible ne compte pas : il sera relu).
    pub fn changed(&mut self) -> bool {
        let Ok(now) = TrustedCas::load(&self.config_dir).map(|t| t.fingerprint()) else {
            return false;
        };
        if self.last.as_deref() == Some(now.as_str()) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// CA de confiance changees : lien recharge (CA et certificat), puis
/// agents connectes deconnectes. Ils se reconnectent aussitot, recoivent les
/// nouvelles CA (`TrustedCas`) et, pendant une rotation, un certificat de la
/// CA suivante. Renvoie les agents deconnectes.
pub fn apply_trust_change(
    endpoint: &Endpoint,
    config_dir: &Path,
    registry: &AgentRegistry,
) -> Result<Vec<ServerId>, String> {
    apply_trust_change_all(std::slice::from_ref(endpoint), config_dir, registry)
}

/// [`apply_trust_change`] pour toutes les ecoutes du lien : chacune est
/// rechargee, puis les agents connectes sont deconnectes une seule fois.
pub fn apply_trust_change_all(
    endpoints: &[Endpoint],
    config_dir: &Path,
    registry: &AgentRegistry,
) -> Result<Vec<ServerId>, String> {
    for endpoint in endpoints {
        reload_link(endpoint, config_dir)?;
    }
    let connected = registry.connected();
    for id in &connected {
        registry.disconnect(*id);
    }
    Ok(connected)
}

fn close(conn: &Connection, code: u32, reason: &str) {
    conn.close(VarInt::from_u32(code), reason.as_bytes());
}

fn peer_leaf(conn: &Connection) -> Option<CertificateDer<'static>> {
    conn.peer_identity()?
        .downcast::<Vec<CertificateDer<'static>>>()
        .ok()?
        .into_iter()
        .next()
}

/// Identifiant et empreinte du certificat de l'agent s'il est enregistre et
/// non revoque ; sinon la connexion est fermee.
async fn authenticate(
    conn: &Connection,
    db: &PgPool,
) -> Option<(ServerId, String, CertificateDer<'static>)> {
    let remote = conn.remote_address();
    let Some((id, fingerprint, der)) = peer_leaf(conn).and_then(|der| {
        pki::agent_id_from_cert(&der).map(|id| (id, pki::fingerprint_sha256(&der), der))
    }) else {
        tracing::warn!("lien agents : certificat sans identifiant d'agent ({remote})");
        close(
            conn,
            error_code::UNAUTHORIZED,
            "certificat sans identifiant d'agent",
        );
        return None;
    };
    match servers::is_authorized(db, id, &fingerprint).await {
        Ok(true) => Some((id, fingerprint, der)),
        Ok(false) => {
            tracing::warn!(
                "lien agents : agent {id} refuse, certificat {fingerprint} inconnu ou revoque ({remote})"
            );
            close(conn, error_code::UNAUTHORIZED, "agent inconnu ou revoque");
            None
        }
        Err(_) => {
            tracing::error!("lien agents : base indisponible, agent {id} refuse");
            close(conn, error_code::INTERNAL, "erreur interne");
            None
        }
    }
}

/// Poignee de main QUIC + TLS puis authentification, en au plus
/// `timeout`. Au-dela, la connexion en cours est abandonnee : quinn la
/// ferme quand sa derniere poignee (`Connecting`) est detruite.
async fn handshake(
    incoming: Incoming,
    db: &PgPool,
    timeout: Duration,
) -> Option<(Connection, (ServerId, String, CertificateDer<'static>))> {
    let remote = incoming.remote_address();
    let attempt = async {
        let conn = match incoming.await {
            Ok(conn) => conn,
            Err(e) => {
                // Provoquable par n'importe qui : pas plus haut que debug.
                tracing::debug!("lien agents : poignee de main refusee ({remote}) : {e}");
                return None;
            }
        };
        let authenticated = authenticate(&conn, db).await?;
        Some((conn, authenticated))
    };
    match tokio::time::timeout(timeout, attempt).await {
        Ok(done) => done,
        Err(_) => {
            tracing::debug!("lien agents : poignee de main de {remote} trop longue, abandonnee");
            None
        }
    }
}

async fn handle(
    incoming: Incoming,
    handshake_permit: HandshakePermit,
    admission: &Arc<Admission>,
    registry: &AgentRegistry,
    db: &PgPool,
    renewals: Option<&certs::Renewals>,
) {
    let remote = incoming.remote_address();
    let timeout = admission.limits().handshake_timeout;
    let Some((conn, (id, fingerprint, leaf))) = handshake(incoming, db, timeout).await else {
        return;
    };
    let Some(connection_permit): Option<ConnectionPermit> = admission.try_establish(remote.ip())
    else {
        tracing::warn!(
            "lien agents : agent {id} refuse ({remote}), {} agents connectes",
            admission.limits().max_connections
        );
        close(&conn, error_code::INTERNAL, "trop d'agents connectes");
        return;
    };

    let Ok(Ok((mut send, mut recv))) = tokio::time::timeout(timeout, conn.accept_bi()).await else {
        close(&conn, error_code::PROTOCOL, "Hello attendu");
        return;
    };
    let hello =
        tokio::time::timeout(timeout, codec::read_frame::<_, AgentToControl>(&mut recv)).await;
    // Hello recu (ou non) : la place de poignee de main est rendue.
    drop(handshake_permit);
    let (version, agent_id) = match hello {
        Ok(Ok(Some(AgentToControl::Hello { version, agent_id }))) => (version, agent_id),
        _ => {
            close(&conn, error_code::PROTOCOL, "Hello attendu");
            return;
        }
    };
    // Version negociee : la plus basse des deux, si l'agent n'est pas plus
    // ancien que `MIN_PROTO_VERSION`.
    let Some(negotiated) = proto::negotiate(version) else {
        tracing::error!(
            "lien agents : agent {id} en version {version} du protocole (plan de controle : {MIN_PROTO_VERSION} a {PROTO_VERSION}), refuse : mettre a jour l'agent"
        );
        registry.set_link_error(
            id,
            format!(
                "Version du protocole incompatible : agent en version {version}, plan de contrôle en version {PROTO_VERSION} (accepte {MIN_PROTO_VERSION} à {PROTO_VERSION}). Mettez à jour Ciphera sur ce serveur."
            ),
        );
        let reason = format!(
            "version {version} du protocole non prise en charge (acceptees {MIN_PROTO_VERSION} a {PROTO_VERSION})"
        );
        close(&conn, error_code::VERSION_MISMATCH, &reason);
        return;
    };
    if agent_id != id {
        tracing::warn!("lien agents : Hello de {agent_id} avec le certificat de {id}, refuse");
        close(
            &conn,
            error_code::UNAUTHORIZED,
            "identifiant different du certificat",
        );
        return;
    }
    if codec::write_frame(
        &mut send,
        &ControlToAgent::Hello {
            version: negotiated,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    let (generation, mut outbox) = registry.attach(id, conn.clone(), negotiated, leaf.to_vec());
    // Relecture apres l'inscription : ferme la course controle -> inscription
    // avec une revocation (UPDATE puis `disconnect`) arrivee entre les deux.
    match servers::is_authorized(db, id, &fingerprint).await {
        Ok(true) => {}
        Ok(false) => {
            registry.detach(id, generation);
            tracing::warn!("lien agents : agent {id} revoque pendant la connexion, refuse");
            close(&conn, error_code::UNAUTHORIZED, "agent inconnu ou revoque");
            return;
        }
        Err(_) => {
            registry.detach(id, generation);
            tracing::error!("lien agents : base indisponible, agent {id} refuse");
            close(&conn, error_code::INTERNAL, "erreur interne");
            return;
        }
    }
    tracing::info!("lien agents : agent {id} connecte ({remote}, protocole v{negotiated})");
    // Adresse (forme canonique), version et derniere connexion. Seulement si
    // cette connexion est toujours la courante du registre : une connexion
    // deja remplacee par une plus recente du meme agent (nouvelle adresse NAT
    // apres une coupure) ne doit pas ecraser l'etat de la vivante. Un echec
    // SQL n'empeche pas la connexion.
    if registry.is_current(id, generation)
        && let Err(e) =
            servers::record_connection(db, id, conn.remote_address().ip(), negotiated).await
    {
        tracing::error!("lien agents : connexion de {id} non notee : {e}");
    }
    // CA de confiance envoyees avant tout certificat renouvele (emis, pendant
    // une rotation, par la CA suivante).
    let trusted = renewals.map(certs::Renewals::trusted_cas);
    match &trusted {
        Some(Ok(trusted)) => {
            let msg = ControlToAgent::TrustedCas {
                ca_pem: trusted.pem(),
            };
            if let Err(e) = registry.send(id, msg) {
                tracing::warn!("lien agents : CA de confiance non envoyees a {id} : {e}");
            }
        }
        Some(Err(e)) => tracing::error!("lien agents : CA de confiance illisibles : {e}"),
        None => {}
    }
    // Certificat renouvele presente pour la premiere fois : il remplace
    // l'ancien. Sinon, certificat a renouveler : demande au signataire.
    let promoted = servers::promote_next_cert(db, id, &fingerprint).await;
    // CA emettrice du certificat presente (suivi de la rotation).
    if let Some(Ok(trusted)) = &trusted
        && let Some(issuer) = trusted.issuer_of(&leaf)
        && let Err(e) = servers::set_issuer(db, id, &fingerprint, &pki::sha256(issuer)).await
    {
        tracing::error!("lien agents : CA emettrice de {id} non notee : {e}");
    }
    match promoted {
        Ok(true) => tracing::info!("lien agents : agent {id}, certificat renouvele en service"),
        Ok(false) => {
            if let Some(renewals) = renewals {
                match renewals.request_agent(id, &leaf, certs::now_unix()) {
                    Ok(true) => tracing::info!(
                        "lien agents : agent {id}, renouvellement du certificat demande au signataire"
                    ),
                    Ok(false) => {}
                    Err(e) => tracing::error!(
                        "lien agents : renouvellement du certificat de {id} non demande : {e}"
                    ),
                }
            }
        }
        Err(e) => {
            tracing::error!("lien agents : certificat renouvele de {id} non enregistre : {e}")
        }
    }
    let writer = tokio::spawn(async move {
        while let Some(msg) = outbox.recv().await {
            if codec::write_frame(&mut send, &msg).await.is_err() {
                break;
            }
        }
    });
    let mut node_info_seen = false;
    loop {
        match codec::read_frame::<_, AgentToControl>(&mut recv).await {
            Ok(Some(AgentToControl::Hello { .. })) => {
                close(&conn, error_code::PROTOCOL, "Hello en double");
                break;
            }
            Ok(Some(msg)) => {
                // Limites des champs (le decodage ne borne une chaine que
                // par la taille de la trame) : rien n'est diffuse.
                if let Err(e) = msg.validate() {
                    tracing::warn!("lien agents : message hors limites de {id} : {e}");
                    close(&conn, error_code::PROTOCOL, "message hors limites");
                    break;
                }
                // Informations du noeud : une fois par connexion, en v7
                // seulement (comme un `Hello` en double, tout autre cas
                // ferme le lien). Enregistrees en base, jamais diffusees ni
                // journalisees (donnees non fiables).
                if let AgentToControl::NodeInfo(info) = &msg {
                    if negotiated < 7 || node_info_seen {
                        tracing::warn!(
                            "lien agents : informations du noeud inattendues de {id} (protocole v{negotiated})"
                        );
                        close(&conn, error_code::PROTOCOL, "NodeInfo inattendu");
                        break;
                    }
                    node_info_seen = true;
                    // Seulement si cette connexion est toujours la courante
                    // (voir `record_connection`) : une connexion remplacee ne
                    // ressuscite pas des informations sur la vivante.
                    if registry.is_current(id, generation) {
                        if let Err(e) = servers::record_node_info(db, id, info).await {
                            tracing::error!(
                                "lien agents : informations du noeud de {id} non enregistrees : {e}"
                            );
                        }
                        // Mise a jour de l'agent conclue par la version
                        // rapportee a la reconnexion (agents::ops).
                        match ops::reconcile_agent_update(db, id, &info.agent_version).await {
                            Ok(true) => tracing::info!(
                                "lien agents : {id} revenu dans la version demandee, mise a jour de l'agent terminee"
                            ),
                            Ok(false) => {}
                            Err(e) => tracing::error!(
                                "lien agents : mise a jour de l'agent de {id} non rapprochee : {e}"
                            ),
                        }
                    }
                    continue;
                }
                // Accuses de suppression, journalises ici ; `DeploymentRemoved`
                // (pose `cleaned_at`, `retention::removed`) et `ProjectRemoved`
                // sont traites par le suivi des deploiements.
                match &msg {
                    AgentToControl::DeploymentRemoved { deployment_id } => {
                        tracing::info!(
                            "lien agents : {id} a supprime le deploiement {deployment_id}"
                        )
                    }
                    AgentToControl::ProjectRemoved { project_id } => {
                        tracing::info!("lien agents : {id} a supprime le projet {project_id}")
                    }
                    _ => {}
                }
                registry.publish(id, msg)
            }
            Ok(None) | Err(codec::Error::Io(_)) => break,
            Err(_) => {
                close(&conn, error_code::PROTOCOL, "message illisible");
                break;
            }
        }
    }
    writer.abort();
    // Cette connexion est-elle encore la courante ? (teste avant `detach`,
    // qui retire le slot.) Une connexion deja remplacee n'ecrit pas la
    // deconnexion : elle ecraserait `last_seen_at` de la vivante.
    let was_current = registry.is_current(id, generation);
    registry.detach(id, generation);
    close(&conn, error_code::NONE, "fin");
    // Place de connexion rendue avant l'ecriture : une base lente ne garde
    // pas le permis apres la fermeture reelle du lien.
    drop(connection_permit);
    if was_current && let Err(e) = servers::record_disconnection(db, id).await {
        tracing::error!("lien agents : deconnexion de {id} non notee : {e}");
    }
    tracing::info!("lien agents : agent {id} deconnecte");
}
