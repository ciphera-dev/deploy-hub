//! `ciphera-agent join` : enrolement d'un serveur distant (ADR 0004).
//!
//! La chaine de jonction `cj1_…` ([`shared::join`]) donne l'acces direct du
//! panneau (`https://<IP>:<port>`), l'epingle de sa cle publique et le jeton.
//! L'agent :
//! 1. refuse s'il est deja enrole (`agent.crt` present) ;
//! 2. genere sa cle (`agent.key`, ECDSA P-256), ou reprend celle d'un essai
//!    interrompu avec le meme jeton (empreinte SHA-256 du jeton gardee a
//!    cote, [`TOKEN_MARKER_FILE`] ; jamais le jeton) : le panneau rend alors
//!    le meme certificat. Une cle gardee pour un autre jeton n'est jamais
//!    reprise (le panneau la refuserait) ;
//! 3. envoie `{ token, csr_pem }` a `POST /v1/agents/enroll` par un client
//!    HTTPS qui n'accepte que le certificat dont la SPKI a le SHA-256 epingle
//!    ([`pinned_client`]) : une autre cle fait echouer la poignee de main,
//!    avant toute requete ;
//! 4. garde sa cle des que le panneau l'a liee au jeton (202 ou 200), puis
//!    attend la signature : `Retry-After` suivi, au moins [`MIN_POLL_WAIT`],
//!    recul double jusqu'a [`MAX_POLL_WAIT`] ; 429 et 503 font attendre de la
//!    meme facon (la route admet 10 appels par minute et par adresse) ;
//!    apres un premier contact, une coupure reseau fait aussi attendre (le
//!    panneau redemarre) ; abandon apres [`GIVE_UP_AFTER`] (duree de vie du
//!    jeton + delai de grace, les constantes du panneau) ;
//! 5. verifie la reponse (certificat de sa cle, emis par la CA rendue, pour
//!    le serveur annonce ; adresse et nom du lien ; cle publique des ordres
//!    signes presente et valide, sinon [`JoinError::MissingOpsKey`] avant
//!    toute ecriture), puis ecrit `ca.crt`, `agent.env`, la cle publique
//!    des ordres et l'identifiant du serveur dans `/etc/ciphera-nodeop`
//!    (root, jamais donnes a l'agent, toujours remplaces par renommage :
//!    [`crate::nodeop::write_trust`]) et enfin `agent.crt` (sa presence
//!    vaut « enrole ») ;
//! 6. en root ([`cli_main`]), donne ces fichiers et leur dossier au compte
//!    [`AGENT_ACCOUNT`], par descripteur et sans suivre de lien
//!    ([`shared::owner`], comme `ciphera init`) ; un echec est fatal, et un
//!    compte absent est refuse avant tout appel au panneau.
//!
//! Le corps de la requete (qui porte le jeton) est construit une fois dans
//! un tampon efface a la liberation, partage par compteur de references
//! ([`bytes::Bytes::from_owner`]) : aucune copie gardee par l'agent. hyper
//! et rustls recopient le corps le temps de l'envoyer (tampon d'ecriture
//! HTTP, enregistrement TLS chiffre en place) ; ces tampons transitoires
//! sont liberes sans effacement, hors de portee de l'agent.
//!
//! Le jeton ne passe jamais en argument (`--join-file` ou `--join-stdin`) et
//! n'apparait dans aucune sortie, aucune erreur, aucun `Debug`. Le fichier
//! `--join-file` n'est pas supprime ici (l'installeur s'en charge).

use std::fmt;
use std::future::Future;
use std::io::{self, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use shared::ids::ServerId;
use shared::join::{ENROLL_GRACE, JOIN_TOKEN_TTL, MAX_JOIN_STRING_LEN, parse_join_string};
use zeroize::Zeroizing;

use crate::config::{
    self, AgentConfig, CA_FILE, CERT_FILE, ENV_FILE, Identity, KEY_FILE, MAX_TRUSTED_CAS,
};

/// Route d'enrolement du panneau.
pub const ENROLL_PATH: &str = "/v1/agents/enroll";
/// Delai maximal d'une requete (connexion comprise).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Attente minimale entre deux appels : au plus 10 par minute, la limite de
/// la route par adresse.
pub const MIN_POLL_WAIT: Duration = Duration::from_secs(6);
/// Plafond du recul exponentiel (un `Retry-After` plus long est suivi).
pub const MAX_POLL_WAIT: Duration = Duration::from_secs(60);
/// Abandon : au-dela, le jeton ne peut plus aboutir cote panneau.
pub const GIVE_UP_AFTER: Duration = JOIN_TOKEN_TTL.saturating_add(ENROLL_GRACE);
/// Echecs reseau consecutifs (panneau injoignable) avant abandon.
pub const MAX_NETWORK_FAILURES: u32 = 5;
/// Taille maximale d'une reponse du panneau.
const MAX_ANSWER_BYTES: usize = 64 * 1024;
/// Taille maximale lue de `--join-file` ou de l'entree standard (la chaine
/// et ses blancs de bord).
const MAX_JOIN_INPUT: u64 = MAX_JOIN_STRING_LEN as u64 + 256;
/// Empreinte (SHA-256 hexadecimal) du jeton pour lequel `agent.key` est
/// gardee, jamais le jeton ; retiree une fois enrole.
pub const TOKEN_MARKER_FILE: &str = ".join-token.sha256";
/// Compte systeme de l'agent, proprietaire de son identite.
pub const AGENT_ACCOUNT: &str = "ciphera-agent";
/// Dossier de confiance des ordres pour un `join` lance hors root (tests,
/// developpement) ; ignore en root, qui ecrit toujours dans
/// [`crate::nodeop::TRUST_DIR`], le seul que lit l'assistant root.
pub const TRUST_DIR_ENV: &str = "CIPHERA_AGENT_TRUST_DIR";

const USAGE: &str = "usage : ciphera-agent join --join-file <chemin> | --join-stdin";

/// Chaine de jonction lue ; le jeton est efface de la memoire a la fin et
/// masque dans `Debug`.
pub struct JoinString {
    panel_url: String,
    pin: String,
    token: Zeroizing<String>,
}

impl JoinString {
    /// Chaine exacte de [`shared::join::join_string`] (blancs de bord
    /// toleres). L'erreur ne reprend rien de l'entree.
    pub fn parse(s: &str) -> Result<Self, JoinError> {
        let (panel_url, pin, token) =
            parse_join_string(s.trim()).ok_or(JoinError::InvalidJoinString)?;
        Ok(Self {
            panel_url,
            pin,
            token: Zeroizing::new(token),
        })
    }

    /// `https://<IP>:<port>` de l'acces direct du panneau.
    pub fn panel_url(&self) -> &str {
        &self.panel_url
    }

    /// SHA-256 (hexadecimal minuscule) de la SPKI du panneau.
    pub fn pin(&self) -> &str {
        &self.pin
    }
}

impl fmt::Debug for JoinString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinString")
            .field("panel_url", &self.panel_url)
            .field("pin", &self.pin)
            .field("token", &"<masque>")
            .finish()
    }
}

/// Echec de l'enrolement. Aucune variante ne porte le jeton ni la chaine.
#[derive(Debug)]
pub enum JoinError {
    /// Chaine de jonction malformee (contenu jamais repris).
    InvalidJoinString,
    /// `agent.crt` existe deja.
    AlreadyEnrolled,
    /// Le serveur joint ne presente pas la cle epinglee : aucune requete
    /// emise.
    PinMismatch,
    /// 403 `enroll_refused` : jeton inconnu, expire ou lie a une autre cle.
    Refused,
    /// Autre refus du panneau (4xx) : statut et code d'erreur JSON.
    Rejected { status: u16, code: String },
    /// Panneau injoignable apres [`MAX_NETWORK_FAILURES`] essais.
    Unreachable(String),
    /// Pas de certificat avant [`GIVE_UP_AFTER`].
    GaveUp,
    /// Le panneau demande (`Retry-After`) une attente qui depasse
    /// [`GIVE_UP_AFTER`].
    RetryBeyondDeadline,
    /// Reponse 200 incoherente ou illisible.
    BadAnswer(&'static str),
    /// Cle de l'agent (generation, CSR, relecture).
    Key(String),
    /// Lecture ou ecriture d'un fichier (nom du fichier).
    Io(&'static str, io::Error),
    /// Construction du client HTTPS.
    Client(String),
    /// Reponse 200 sans cle publique des ordres signes (`ops_public_key`
    /// absent ou nul : panneau anterieur, ou sans signataire) : rien n'est
    /// ecrit, une confiance deja presente n'est jamais gardee pour une
    /// nouvelle identite (suivi T12).
    MissingOpsKey,
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJoinString => write!(
                f,
                "chaîne de jonction invalide (copier la commande complète affichée par le panneau)"
            ),
            Self::AlreadyEnrolled => write!(
                f,
                "ce serveur est déjà enrôlé ({CERT_FILE} existe) ; pour le rattacher à nouveau, \
                 révoquer le serveur dans le panneau puis réinstaller"
            ),
            Self::PinMismatch => write!(
                f,
                "le serveur joint ne présente pas la clé attendue du panneau : enrôlement \
                 interrompu avant tout envoi (adresse erronée ou interception)"
            ),
            Self::Refused => write!(
                f,
                "jeton de jonction refusé par le panneau (inconnu, expiré ou déjà utilisé par \
                 une autre clé) : créer un nouveau jeton dans le panneau"
            ),
            Self::Rejected { status, code } if code.is_empty() => {
                write!(f, "demande refusée par le panneau (HTTP {status})")
            }
            Self::Rejected { status, code } => {
                write!(f, "demande refusée par le panneau (HTTP {status}, {code})")
            }
            Self::Unreachable(e) => write!(f, "panneau injoignable : {e}"),
            Self::GaveUp => write!(
                f,
                "aucun certificat après {} min (durée de vie du jeton et délai de grâce) : \
                 vérifier le signataire du panneau, puis créer un nouveau jeton",
                GIVE_UP_AFTER.as_secs() / 60
            ),
            Self::RetryBeyondDeadline => write!(
                f,
                "le panneau demande d'attendre au-delà de la validité du jeton : réessayer \
                 plus tard avec un nouveau jeton créé dans le panneau"
            ),
            Self::BadAnswer(why) => write!(f, "réponse du panneau refusée : {why}"),
            Self::Key(e) => write!(f, "clé de l'agent : {e}"),
            Self::Io(file, e) => write!(f, "{file} : {e}"),
            Self::Client(e) => write!(f, "client HTTPS : {e}"),
            Self::MissingOpsKey => write!(
                f,
                "le panneau n'a pas rendu de clé de signature des ordres : enrôlement refusé \
                 (les actions serveur seraient toutes refusées sur ce nœud). Mettre le panneau \
                 à jour, ou vérifier tls/ops-sign.key dans son journal, puis recommencer avec \
                 un nouveau jeton"
            ),
        }
    }
}

impl std::error::Error for JoinError {}

/// Temps ecoule et attente, injectables (tests sans attente reelle).
pub trait Clock {
    /// Temps ecoule depuis le debut de l'enrolement.
    fn elapsed(&self) -> Duration;
    /// Attend `d`.
    fn sleep(&mut self, d: Duration) -> impl Future<Output = ()> + Send;
}

/// Horloge reelle (tokio).
pub struct SystemClock(Instant);

impl SystemClock {
    pub fn start() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&mut self, d: Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(d)
    }
}

/// Verificateur rustls : seul le certificat dont la SPKI a ce SHA-256 est
/// accepte (ni nom, ni chaine, ni date : l'epingle est la confiance, et
/// elle survit au renouvellement du certificat du panneau). Les signatures
/// de la poignee de main sont verifiees avec la cle de ce certificat.
#[derive(Debug)]
struct PinVerifier {
    pin: [u8; 32],
    /// Pose a la premiere cle differente (diagnostic de [`JoinError::PinMismatch`]).
    mismatch: Arc<AtomicBool>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let pinned = pki::public_key_der(end_entity)
            .is_some_and(|spki| Sha256::digest(&spki).as_slice() == self.pin);
        if pinned {
            Ok(ServerCertVerified::assertion())
        } else {
            self.mismatch.store(true, Ordering::Relaxed);
            Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Epingle hexadecimale (64 caracteres minuscules) en octets.
fn pin_bytes(pin_sha256_hex: &str) -> Option<[u8; 32]> {
    if !shared::join::valid_pin(pin_sha256_hex) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(pin_sha256_hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Client et indicateur « cle differente » de son verificateur.
fn build_client(pin_sha256_hex: &str) -> Result<(reqwest::Client, Arc<AtomicBool>), JoinError> {
    let pin = pin_bytes(pin_sha256_hex).ok_or(JoinError::InvalidJoinString)?;
    let provider = Arc::new(shared::tls::provider());
    let mismatch = Arc::new(AtomicBool::new(false));
    let verifier = PinVerifier {
        pin,
        mismatch: mismatch.clone(),
        algorithms: provider.signature_verification_algorithms,
    };
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| JoinError::Client(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(REQUEST_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .user_agent(concat!("ciphera-agent/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| JoinError::Client(describe(&e)))?;
    Ok((client, mismatch))
}

/// Client HTTPS du panneau : TLS 1.3, fournisseur commun
/// (`shared::tls::provider`, X25519MLKEM768 en tete), seul le certificat
/// dont la SPKI a ce SHA-256 (hexadecimal minuscule) est accepte ; aucune
/// redirection suivie, aucun proxy, delai de [`REQUEST_TIMEOUT`].
pub fn pinned_client(pin_sha256_hex: &str) -> Result<reqwest::Client, JoinError> {
    build_client(pin_sha256_hex).map(|(client, _)| client)
}

/// Serveur enrole (cle publique des ordres ecrite dans le dossier de
/// confiance du noeud).
#[derive(Debug)]
pub struct Joined {
    pub server_id: ServerId,
}

/// Enrole ce serveur : identite ecrite dans `dir`, confiance des ordres
/// signes dans `trust_dir` (root, voir [`crate::nodeop::write_trust`]).
pub async fn join(dir: &Path, trust_dir: &Path, join: &str) -> Result<Joined, JoinError> {
    join_into(dir, trust_dir, join, &mut SystemClock::start()).await
}

/// [`join`] avec une horloge donnee.
pub async fn join_into<C: Clock>(
    dir: &Path,
    trust_dir: &Path,
    join: &str,
    clock: &mut C,
) -> Result<Joined, JoinError> {
    let join = JoinString::parse(join)?;
    if std::fs::symlink_metadata(dir.join(CERT_FILE)).is_ok() {
        return Err(JoinError::AlreadyEnrolled);
    }
    let (client, mismatch) = build_client(&join.pin)?;
    let marker = token_marker(&join.token);
    let (key, mut key_kept) = load_or_generate_key(dir, &marker)?;
    let csr = key.csr_pem().map_err(|e| JoinError::Key(e.to_string()))?;
    let csr_json = serde_json::to_string(&csr).map_err(|e| JoinError::Key(e.to_string()))?;
    let body = request_body(&join.token, &csr_json);
    let url = format!("{}{ENROLL_PATH}", join.panel_url);
    let mut backoff = MIN_POLL_WAIT;
    let mut network_failures = 0;
    // Vrai des la premiere reponse HTTP : le panneau existe, une coupure
    // ensuite (redemarrage) fait attendre jusqu'a l'echeance.
    let mut contacted = false;
    loop {
        let sent = client
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.clone())
            .send()
            .await;
        let answer = match sent {
            Ok(res) => read_answer(res).await,
            Err(e) => Err(e),
        };
        let advised = match answer {
            Err(e) => {
                if mismatch.load(Ordering::Relaxed) {
                    return Err(JoinError::PinMismatch);
                }
                if !contacted {
                    network_failures += 1;
                    if network_failures >= MAX_NETWORK_FAILURES {
                        return Err(JoinError::Unreachable(describe(&e)));
                    }
                }
                None
            }
            Ok((status, retry_after, bytes)) => {
                contacted = true;
                match status {
                    200 => {
                        if !key_kept {
                            keep_key(dir, &key, &marker)?;
                        }
                        let joined = finish(dir, trust_dir, &key, &bytes)?;
                        // Enrole : l'empreinte ne sert plus.
                        let _ = std::fs::remove_file(dir.join(TOKEN_MARKER_FILE));
                        return Ok(joined);
                    }
                    // Demande deposee : la cle est liee au jeton, a garder
                    // (avec l'empreinte du jeton) pour reprendre apres une
                    // interruption.
                    202 => {
                        if !key_kept {
                            keep_key(dir, &key, &marker)?;
                            key_kept = true;
                        }
                        retry_after
                    }
                    403 => return Err(JoinError::Refused),
                    // Trop d'appels, enrolement momentanement indisponible,
                    // panneau en difficulte : attendre.
                    429 | 500..=599 => retry_after,
                    _ => {
                        return Err(JoinError::Rejected {
                            status,
                            code: error_code(&bytes),
                        });
                    }
                }
            }
        };
        let elapsed = clock.elapsed();
        let advised = advised.unwrap_or_default();
        let pause = backoff.max(advised);
        if elapsed.saturating_add(pause) > GIVE_UP_AFTER {
            // Le recul seul tenait dans le delai : c'est la demande du
            // panneau qui le depasse.
            if advised > backoff && elapsed.saturating_add(backoff) <= GIVE_UP_AFTER {
                return Err(JoinError::RetryBeyondDeadline);
            }
            return Err(JoinError::GaveUp);
        }
        clock.sleep(pause).await;
        backoff = backoff.saturating_mul(2).min(MAX_POLL_WAIT);
    }
}

/// Corps JSON `{"token":…,"csr_pem":…}` construit une fois, a la taille
/// exacte (aucune reallocation qui laisserait une copie du jeton), dans un
/// tampon efface a la liberation, partage sans copie entre les appels.
fn request_body(token: &str, csr_json: &str) -> bytes::Bytes {
    // Jeton deja valide (`cj_` + base64 URL) : rien a echapper en JSON.
    let parts: [&[u8]; 5] = [
        br#"{"token":""#,
        token.as_bytes(),
        br#"","csr_pem":"#,
        csr_json.as_bytes(),
        b"}",
    ];
    let mut body = Zeroizing::new(Vec::with_capacity(parts.iter().map(|p| p.len()).sum()));
    for part in parts {
        body.extend_from_slice(part);
    }
    bytes::Bytes::from_owner(body)
}

/// SHA-256 hexadecimal du jeton : marque la cle gardee pour ce jeton sans
/// rien en reveler d'utilisable (32 octets aleatoires).
pub fn token_marker(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Fichiers de l'identite et leur dossier, a donner au compte de l'agent
/// apres `join` (le dossier aussi, comme `ciphera init`).
pub fn ownership_targets(dir: &Path) -> Vec<PathBuf> {
    let mut targets: Vec<PathBuf> = [KEY_FILE, CA_FILE, ENV_FILE, CERT_FILE]
        .iter()
        .map(|f| dir.join(f))
        .collect();
    targets.push(dir.to_path_buf());
    targets
}

/// Statut, `Retry-After` (secondes) et corps borne d'une reponse.
async fn read_answer(
    mut res: reqwest::Response,
) -> Result<(u16, Option<Duration>, Vec<u8>), reqwest::Error> {
    let status = res.status().as_u16();
    let retry_after = res
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        if body.len() + chunk.len() > MAX_ANSWER_BYTES {
            // Reponse demesuree : tronquee, donc illisible plus loin.
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, retry_after, body))
}

/// Code `error` d'une reponse JSON du panneau, s'il a la forme attendue
/// (`[a-z_]`, 64 caracteres au plus), sinon vide.
fn error_code(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error")?.as_str().map(str::to_string))
        .filter(|c| {
            !c.is_empty() && c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        })
        .unwrap_or_default()
}

/// Erreur et ses causes, sur une ligne.
fn describe(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        out.push_str(" : ");
        out.push_str(&s.to_string());
        source = s.source();
    }
    out
}

/// Cle d'un essai precedent avec le meme jeton (`agent.key` sans
/// `agent.crt`, empreinte [`TOKEN_MARKER_FILE`] egale a `marker`), ou
/// nouvelle cle ; vrai si elle est deja sur disque. Sous Unix, la cle gardee
/// est relue sans suivre de lien, en 0600, a l'agent ou au compte qui lance
/// `join`. Une cle gardee pour un autre jeton (ou sans empreinte) n'est pas
/// reprise : elle sera remplacee au premier 202 ou 200.
fn load_or_generate_key(dir: &Path, marker: &str) -> Result<(pki::AgentKey, bool), JoinError> {
    let path = dir.join(KEY_FILE);
    if kept_marker(dir).as_deref() == Some(marker) {
        let pem = Zeroizing::new(
            config::read_key_owned(&path, owner_may_keep_key)
                .map_err(|e| JoinError::Key(e.to_string()))?,
        );
        let text = std::str::from_utf8(&pem)
            .map_err(|_| JoinError::Key(format!("{KEY_FILE} illisible")))?;
        let key = pki::AgentKey::from_pem(text).map_err(|e| JoinError::Key(e.to_string()))?;
        return Ok((key, true));
    }
    let key = pki::AgentKey::generate().map_err(|e| JoinError::Key(e.to_string()))?;
    Ok((key, false))
}

/// Empreinte gardee (64 caracteres hexadecimaux), lue sans suivre de lien
/// sous Unix ; `None` si absente ou d'une autre forme.
fn kept_marker(dir: &Path) -> Option<String> {
    let path = dir.join(TOKEN_MARKER_FILE);
    #[cfg(unix)]
    let file = shared::owner::open_nofollow(&path).ok()?;
    #[cfg(not(unix))]
    let file = std::fs::File::open(&path).ok()?;
    let mut text = String::new();
    file.take(65).read_to_string(&mut text).ok()?;
    shared::join::valid_pin(&text).then_some(text)
}

/// Proprietaire admis d'une cle gardee : le compte qui lance `join` (root)
/// ou celui de l'agent.
#[cfg(unix)]
fn owner_may_keep_key(uid: u32) -> bool {
    uid == rustix::process::geteuid().as_raw()
        || shared::owner::account_ids(AGENT_ACCOUNT).is_some_and(|(agent, _)| agent == uid)
}

#[cfg(not(unix))]
fn owner_may_keep_key(_uid: u32) -> bool {
    true
}

/// Cree `dir` (0700 sous Unix) s'il manque.
fn ensure_dir(dir: &Path) -> Result<(), JoinError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| JoinError::Io("dossier de l'agent", e))
}

/// `agent.key` en 0600, ecrit d'un coup (fichier temporaire, renommage),
/// puis l'empreinte du jeton auquel elle est liee.
fn keep_key(dir: &Path, key: &pki::AgentKey, marker: &str) -> Result<(), JoinError> {
    ensure_dir(dir)?;
    config::replace_file(dir, KEY_FILE, key.key_pem().as_bytes())
        .map_err(|e| JoinError::Io(KEY_FILE, e))?;
    config::replace_file(dir, TOKEN_MARKER_FILE, marker.as_bytes())
        .map_err(|e| JoinError::Io(TOKEN_MARKER_FILE, e))
}

/// Adresse du lien : `ip:port` canonique, port non nul, IP specifiee.
fn link_addr(text: &str) -> Option<SocketAddr> {
    let addr: SocketAddr = text.parse().ok()?;
    (addr.port() != 0 && !addr.ip().is_unspecified() && addr.to_string() == text).then_some(addr)
}

/// Reponse 200 : verifiee (cle des ordres comprise), puis `ca.crt`,
/// `agent.env`, la confiance des ordres signes (`trust_dir`) et `agent.crt`.
fn finish(
    dir: &Path,
    trust_dir: &Path,
    key: &pki::AgentKey,
    body: &[u8],
) -> Result<Joined, JoinError> {
    let v: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| JoinError::BadAnswer("JSON illisible"))?;
    let field = |name: &'static str| {
        v.get(name)
            .and_then(serde_json::Value::as_str)
            .ok_or(JoinError::BadAnswer("champ manquant"))
    };
    let server_id: ServerId = field("server_id")?
        .parse()
        .map_err(|_| JoinError::BadAnswer("identifiant de serveur illisible"))?;
    let cert_pem = field("cert_pem")?;
    let ca_pem = field("ca_pem")?;
    let addr =
        link_addr(field("link_addr")?).ok_or(JoinError::BadAnswer("adresse du lien invalide"))?;
    let name = field("link_server_name")?;
    if !config::valid_link_name(name) {
        return Err(JoinError::BadAnswer("nom du lien invalide"));
    }
    let identity = Identity::from_pem(
        cert_pem.as_bytes(),
        key.key_pem().as_bytes(),
        ca_pem.as_bytes(),
    )
    .map_err(|_| JoinError::BadAnswer("certificat ou CA illisibles"))?;
    if identity.agent_id != server_id {
        return Err(JoinError::BadAnswer("certificat d'un autre serveur"));
    }
    if identity.ca.len() > MAX_TRUSTED_CAS || !identity.ca.iter().all(|ca| pki::is_root_ca(ca)) {
        return Err(JoinError::BadAnswer("CA de l'instance invalides"));
    }
    if !identity
        .ca
        .iter()
        .any(|ca| pki::issued_by(ca, &identity.cert))
    {
        return Err(JoinError::BadAnswer(
            "certificat non émis par la CA de l'instance",
        ));
    }
    if pki::public_key_der(&identity.cert).as_deref() != Some(key.public_key_der()) {
        return Err(JoinError::BadAnswer("certificat d'une autre clé"));
    }
    // Cle des ordres obligatoire (suivi T12) : sans elle, l'ancienne
    // confiance du dossier resterait associee a cette nouvelle identite.
    let ops_key = match v.get("ops_public_key") {
        None | Some(serde_json::Value::Null) => return Err(JoinError::MissingOpsKey),
        Some(value) => value
            .as_str()
            .and_then(shared::opsig::PublicKey::parse)
            .ok_or(JoinError::BadAnswer("clé de signature des ordres invalide"))?,
    };
    ensure_dir(dir)?;
    let write = |file: &'static str, data: &[u8]| {
        config::replace_file(dir, file, data).map_err(|e| JoinError::Io(file, e))
    };
    write(CA_FILE, ca_pem.as_bytes())?;
    write(
        ENV_FILE,
        format!(
            "CIPHERA_AGENT_ROLE=node\n\
             CIPHERA_AGENT_CONTROL_ADDR={addr}\n\
             CIPHERA_AGENT_SERVER_NAME={name}\n"
        )
        .as_bytes(),
    )?;
    // Toujours reecrites (renommage), jamais laissees d'une installation
    // precedente.
    crate::nodeop::write_trust(trust_dir, &ops_key, server_id.0)
        .map_err(|e| JoinError::Io("dossier de confiance des ordres", e))?;
    // En dernier : sa presence vaut « enrole ».
    write(CERT_FILE, cert_pem.as_bytes())?;
    Ok(Joined { server_id })
}

/// Refus des arguments (le contenu n'est jamais repris).
enum CliError {
    Usage(&'static str),
    Join(JoinError),
    /// Echec propre a la commande (compte de l'agent, proprietaire) : texte
    /// sans secret.
    Setup(String),
}

/// Mode `ciphera-agent join --join-file <chemin> | --join-stdin` (root,
/// lance par `install.sh --join`) : `None` si `args` ne le demande pas,
/// sinon le code de sortie (0 enrole, 1 echec, 2 arguments invalides).
/// Dossier de l'identite : `CIPHERA_AGENT_DIR`, sinon `/etc/ciphera-agent`.
pub fn cli_main(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some("join") {
        return None;
    }
    Some(match cli(&args[2..]) {
        Ok((id, warning)) => {
            if let Some(w) = warning {
                eprintln!("ciphera-agent join : attention : {w}");
            }
            println!(
                "ciphera-agent join : serveur {id} enrôlé ; démarrer l'agent \
                 (systemctl restart ciphera-agent)"
            );
            0
        }
        Err(CliError::Usage(why)) => {
            eprintln!("ciphera-agent join : {why}\n{USAGE}");
            2
        }
        Err(CliError::Join(e)) => {
            eprintln!("ciphera-agent join : {e}");
            1
        }
        Err(CliError::Setup(why)) => {
            eprintln!("ciphera-agent join : {why}");
            1
        }
    })
}

/// Source de la chaine (lue apres les controles prealables).
enum Source<'a> {
    File(&'a str),
    Stdin,
}

/// Identifiant enrole et, hors root seulement, l'avertissement du
/// changement de proprietaire non fait. En root (installeur), le compte de
/// l'agent est exige avant tout appel au panneau (le jeton n'est pas
/// consomme), et un changement de proprietaire impossible est un echec :
/// l'agent ne pourrait pas lire son identite.
fn cli(args: &[String]) -> Result<(ServerId, Option<String>), CliError> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let source = match args.as_slice() {
        ["--join-file", path] => Source::File(path),
        ["--join-stdin"] => Source::Stdin,
        [flag, ..] if *flag == "--join" || flag.starts_with("--join=") => {
            return Err(CliError::Usage(
                "la chaîne de jonction ne passe jamais en argument (visible dans la liste des \
                 processus) : utiliser --join-file <chemin> ou --join-stdin",
            ));
        }
        _ => return Err(CliError::Usage("arguments invalides")),
    };
    let root = shared::owner::running_as_root();
    if root && shared::owner::account_ids(AGENT_ACCOUNT).is_none() {
        return Err(CliError::Setup(format!(
            "compte {AGENT_ACCOUNT} introuvable : le créer avant l'enrôlement (install.sh le \
             crée) ; chaîne non utilisée"
        )));
    }
    let input = match source {
        Source::File(path) => {
            let file = std::fs::File::open(path).map_err(|e| {
                CliError::Join(JoinError::Io("fichier de la chaîne de jonction", e))
            })?;
            read_input(file)?
        }
        Source::Stdin => read_input(io::stdin().lock())?,
    };
    let dir = std::env::var("CIPHERA_AGENT_DIR")
        .ok()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| AgentConfig::DEFAULT_DIR.to_string());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::Join(JoinError::Client(e.to_string())))?;
    let dir = Path::new(&dir);
    // Confiance des ordres signes : en root, chemin fixe, celui que lit
    // l'assistant root ; reste a root (jamais donne au compte de l'agent).
    let trust_dir = match std::env::var_os(TRUST_DIR_ENV) {
        Some(d) if !root && !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(crate::nodeop::TRUST_DIR),
    };
    let joined = runtime
        .block_on(join(dir, &trust_dir, &input))
        .map_err(CliError::Join)?;
    // L'identite revient au compte de l'agent, qui doit la lire au
    // demarrage.
    let warning = shared::owner::chown_all(&ownership_targets(dir), AGENT_ACCOUNT);
    if root && let Some(why) = &warning {
        return Err(CliError::Setup(format!(
            "identité écrite dans {}, mais {why} : l'agent ne pourrait pas la lire. \
             Recommencer : sudo sh uninstall.sh --purge, puis install.sh avec un nouveau jeton",
            dir.display()
        )));
    }
    Ok((joined.server_id, warning))
}

/// Lit la chaine (bornee), en memoire effacee apres usage.
fn read_input(source: impl Read) -> Result<Zeroizing<String>, CliError> {
    let mut buf = Zeroizing::new(Vec::new());
    source
        .take(MAX_JOIN_INPUT)
        .read_to_end(&mut buf)
        .map_err(|e| CliError::Join(JoinError::Io("chaîne de jonction", e)))?;
    let text =
        std::str::from_utf8(&buf).map_err(|_| CliError::Join(JoinError::InvalidJoinString))?;
    Ok(Zeroizing::new(text.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_names_are_dns_names_only() {
        for good in ["localhost", "link.example.com", "a-1.b"] {
            assert!(config::valid_link_name(good), "{good}");
        }
        for bad in [
            "",
            "203.0.113.7",
            "::1",
            "Localhost",
            "localhost\nX=1",
            "local host",
            "a=b",
            ".a",
            "a.",
            "-a",
            &"a".repeat(254),
        ] {
            assert!(!config::valid_link_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn link_addresses_are_canonical() {
        assert!(link_addr("203.0.113.7:7443").is_some());
        assert!(link_addr("[2001:db8::1]:7443").is_some());
        for bad in [
            "203.0.113.7:0",
            "0.0.0.0:7443",
            "203.0.113.7",
            "x:1",
            " 1.2.3.4:5",
        ] {
            assert!(link_addr(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn pins_decode_from_lowercase_hex_only() {
        let hex = "00ff".repeat(16);
        let bytes = pin_bytes(&hex).unwrap();
        assert_eq!(bytes[0], 0);
        assert_eq!(bytes[1], 0xff);
        assert!(pin_bytes(&hex.to_uppercase()).is_none());
        assert!(pin_bytes("00ff").is_none());
    }

    /// Apres `join` en root : les fichiers de l'identite et leur dossier
    /// passent au compte de l'agent (meme liste que `ciphera init`).
    #[test]
    fn enrolled_files_go_to_the_agent_account() {
        let dir = Path::new("/etc/ciphera-agent");
        let targets = ownership_targets(dir);
        for file in [KEY_FILE, CERT_FILE, CA_FILE, ENV_FILE] {
            assert!(targets.contains(&dir.join(file)), "{file}");
        }
        assert!(targets.contains(&dir.to_path_buf()));
        assert_eq!(AGENT_ACCOUNT, "ciphera-agent");
    }

    /// Empreinte du jeton gardee a cote de la cle : SHA-256 hexadecimal,
    /// jamais le jeton.
    #[test]
    fn token_marker_is_a_digest() {
        let marker = token_marker("cj_secret");
        assert_eq!(marker.len(), 64);
        assert!(!marker.contains("secret"));
        assert_ne!(marker, token_marker("cj_other"));
    }

    #[test]
    fn error_codes_are_kept_only_when_well_formed() {
        assert_eq!(error_code(br#"{"error":"invalid_csr"}"#), "invalid_csr");
        assert_eq!(error_code(br#"{"error":"x\ny"}"#), "");
        assert_eq!(error_code(b"pas du json"), "");
    }
}
