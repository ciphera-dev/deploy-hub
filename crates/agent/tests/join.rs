//! `ciphera-agent join` : enrolement d'un noeud aupres du panneau par une
//! chaine de jonction, contre un serveur HTTPS de test (certificat de la PKI
//! de l'instance, meme fournisseur TLS que le panneau).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ciphera_agent::config::{CA_FILE, CERT_FILE, ENV_FILE, Identity, KEY_FILE};
use ciphera_agent::join::{
    self, Clock, GIVE_UP_AFTER, JoinError, MAX_POLL_WAIT, MIN_POLL_WAIT, TOKEN_MARKER_FILE,
};
use ciphera_agent::nodeop;
use rustls::NamedGroup;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};
use shared::ids::ServerId;
use shared::join::join_string;

/// Jeton de test (forme valide, 32 octets en base64 URL).
const TOKEN: &str = "cj_U0VDUkVULVRPS0VOLWRvLW5vdC1wcmludC0wMTIzNDU";
/// Second jeton (nouveau jeton cree apres un essai abandonne).
const TOKEN_B: &str = "cj_QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE";

// --- Serveur HTTPS de test ---------------------------------------------------

/// Requete recue (apres une poignee de main reussie).
#[derive(Clone, Debug)]
struct Request {
    method: String,
    path: String,
    body: String,
}

/// Reponse : statut, en-tetes, corps.
struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

impl Answer {
    fn new(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn retry_after(mut self, secs: u64) -> Self {
        self.headers.push(("Retry-After", secs.to_string()));
        self
    }

    /// Connexion fermee apres la requete, sans reponse (panneau qui
    /// redemarre) : erreur reseau cote agent.
    fn hang_up() -> Self {
        Self::new(0, "")
    }

    fn pending(secs: u64) -> Self {
        Self::new(202, &format!(r#"{{"retry_after_secs":{secs}}}"#)).retry_after(secs)
    }
}

type Handler = Box<dyn FnMut(&Request) -> Answer + Send>;
/// Alteration d'une reponse 200 (test des reponses incoherentes).
type Tamper = Box<dyn Fn(&mut serde_json::Value) + Send + Sync>;

#[derive(Default)]
struct Seen {
    requests: Vec<Request>,
    /// Connexions TCP acceptees (poignee de main reussie ou non).
    connections: usize,
    /// Groupe d'echange de cles negocie, par poignee de main reussie.
    groups: Vec<Option<NamedGroup>>,
}

/// Panneau de test : `https://127.0.0.1:<port>`, une requete par connexion.
struct Panel {
    addr: SocketAddr,
    pin: String,
    seen: Arc<Mutex<Seen>>,
}

impl Panel {
    fn start(handler: Handler) -> Self {
        let ca = pki::Ca::generate("Ciphera CA").unwrap();
        let cert = ca.issue_server_cert(&["localhost".into()]).unwrap();
        Self::start_with(&cert, handler)
    }

    fn start_with(cert: &pki::CertBundle, handler: Handler) -> Self {
        Self::start_versions(cert, handler, rustls::DEFAULT_VERSIONS)
    }

    /// Panneau limite a TLS 1.2 (refuse par l'agent, TLS 1.3 seul).
    fn start_tls12(handler: Handler) -> Self {
        let ca = pki::Ca::generate("Ciphera CA").unwrap();
        let cert = ca.issue_server_cert(&["localhost".into()]).unwrap();
        Self::start_versions(&cert, handler, &[&rustls::version::TLS12])
    }

    fn start_versions(
        cert: &pki::CertBundle,
        mut handler: Handler,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> Self {
        let der = CertificateDer::from_pem_slice(cert.cert_pem.as_bytes()).unwrap();
        let key = PrivateKeyDer::from_pem_slice(cert.key_pem.as_ref().unwrap().as_bytes()).unwrap();
        let pin = pin_of(&der);
        let config = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(shared::tls::provider()))
                .with_protocol_versions(versions)
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![der], key)
                .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let shared_seen = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(tcp) = stream else { return };
                shared_seen.lock().unwrap().connections += 1;
                let _ = tcp.set_read_timeout(Some(Duration::from_secs(10)));
                let conn = rustls::ServerConnection::new(config.clone()).unwrap();
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                let Some(request) = read_request(&mut tls) else {
                    continue;
                };
                let group = tls.conn.negotiated_key_exchange_group().map(|g| g.name());
                let answer = handler(&request);
                {
                    let mut s = shared_seen.lock().unwrap();
                    s.requests.push(request);
                    s.groups.push(group);
                }
                if answer.status == 0 {
                    continue;
                }
                let mut out = format!(
                    "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    answer.status,
                    answer.body.len()
                );
                for (name, value) in &answer.headers {
                    out.push_str(&format!("{name}: {value}\r\n"));
                }
                out.push_str("\r\n");
                out.push_str(&answer.body);
                let _ = tls.write_all(out.as_bytes());
                let _ = tls.flush();
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        });
        Self { addr, pin, seen }
    }

    fn url(&self) -> String {
        format!("https://{}", self.addr)
    }

    fn join_with_pin(&self, pin: &str) -> String {
        join_string(&self.url(), pin, TOKEN)
    }

    fn join(&self) -> String {
        self.join_with_pin(&self.pin)
    }

    fn join_token(&self, token: &str) -> String {
        join_string(&self.url(), &self.pin, token)
    }

    fn requests(&self) -> Vec<Request> {
        self.seen.lock().unwrap().requests.clone()
    }
}

/// Lit une requete HTTP/1.1 (en-tetes puis `Content-Length` octets) ;
/// `None` si la poignee de main ou la lecture echoue.
fn read_request<S: Read>(stream: &mut S) -> Option<Request> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).ok()? == 0 {
            return None;
        }
        buf.push(byte[0]);
    }
    let head = String::from_utf8(buf).ok()?;
    let mut lines = head.lines();
    let mut first = lines.next()?.split(' ');
    let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
    let len = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        body: String::from_utf8(body).ok()?,
    })
}

/// SHA-256 hexadecimal minuscule de la SPKI d'un certificat.
fn pin_of(der: &[u8]) -> String {
    Sha256::digest(pki::public_key_der(der).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// CA de l'instance qui signe les CSR recues, comme le signataire root.
struct Signer {
    ca: pki::Ca,
    id: ServerId,
    /// Cle publique des ordres signes rendue (`ops_public_key`), ou rien
    /// (panneau anterieur aux ordres signes).
    ops_key: Option<serde_json::Value>,
}

impl Signer {
    /// Panneau qui rend une cle publique des ordres valide (cas courant).
    fn new() -> Self {
        let (key, _) = shared::opsig::SigningKey::generate().unwrap();
        Self::with_ops_key(key.public_key().to_text().into())
    }

    /// Panneau anterieur aux ordres signes : pas de `ops_public_key`.
    fn without_ops_key() -> Self {
        Self {
            ca: pki::Ca::generate("Ciphera CA").unwrap(),
            id: ServerId::new(),
            ops_key: None,
        }
    }

    /// Panneau qui rend `value` comme cle publique de ses ordres signes.
    fn with_ops_key(value: serde_json::Value) -> Self {
        Self {
            ops_key: Some(value),
            ..Self::without_ops_key()
        }
    }

    /// Reponse 200 pour la CSR de `request`.
    fn issue(&self, request: &Request) -> Answer {
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        let spki = pki::csr_public_key(body["csr_pem"].as_str().unwrap()).unwrap();
        let cert = self.ca.issue_agent_cert(self.id, &spki).unwrap();
        let mut answer = serde_json::json!({
            "server_id": self.id.to_string(),
            "cert_pem": cert.cert_pem,
            "ca_pem": self.ca.cert_pem(),
            "link_addr": "203.0.113.7:7443",
            "link_server_name": "localhost",
        });
        if let Some(key) = &self.ops_key {
            answer["ops_public_key"] = key.clone();
        }
        Answer::new(200, &answer.to_string())
    }
}

// --- Horloge simulee ---------------------------------------------------------

/// Aucune attente reelle : le temps avance de chaque attente demandee.
#[derive(Default)]
struct FakeClock {
    now: Duration,
    waits: Vec<Duration>,
}

impl Clock for FakeClock {
    fn elapsed(&self) -> Duration {
        self.now
    }

    fn sleep(&mut self, d: Duration) -> impl Future<Output = ()> + Send {
        self.now += d;
        self.waits.push(d);
        std::future::ready(())
    }
}

/// Dossier vide propre au test.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ciphera-join-{name}-{}-{}",
            std::process::id(),
            ServerId::new()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        let _ = std::fs::remove_dir_all(trust_of(&self.0));
    }
}

/// Dossier de confiance des ordres associe au dossier de l'agent `dir` :
/// `<dir>.trust`, a cote (jamais dans le dossier de l'agent).
fn trust_of(dir: &Path) -> PathBuf {
    let mut path = dir.as_os_str().to_owned();
    path.push(".trust");
    PathBuf::from(path)
}

/// Enrolement ; confiance des ordres dans [`trust_of`]`(dir)`.
async fn run(dir: &Path, join_str: &str) -> (Result<ServerId, JoinError>, FakeClock) {
    let mut clock = FakeClock::default();
    let result = join::join_into(dir, &trust_of(dir), join_str, &mut clock)
        .await
        .map(|j| j.server_id);
    (result, clock)
}

fn assert_secret_free(text: &str, join_str: &str) {
    assert!(!text.contains(TOKEN), "jeton affiche : {text}");
    assert!(
        !text.contains(&TOKEN[3..]),
        "corps du jeton affiche : {text}"
    );
    assert!(
        !text.contains(join_str),
        "chaine de jonction affichee : {text}"
    );
}

// --- Tests -------------------------------------------------------------------

#[tokio::test]
async fn join_writes_identity_and_env_file() {
    let signer = Signer::new();
    let id = signer.id;
    let panel = Panel::start(Box::new(move |r| signer.issue(r)));
    let dir = Dir::new("ok");

    let (result, clock) = run(&dir.0, &panel.join()).await;
    assert_eq!(result.unwrap(), id);
    assert!(clock.waits.is_empty());

    let requests = panel.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/v1/agents/enroll");
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body["token"], TOKEN);
    let csr_key = pki::csr_public_key(body["csr_pem"].as_str().unwrap()).unwrap();

    assert_eq!(dir.files(), [CERT_FILE, ENV_FILE, KEY_FILE, CA_FILE]);
    let identity = Identity::load(&dir.0).unwrap();
    assert_eq!(identity.agent_id, id);
    let key =
        pki::AgentKey::from_pem(&std::fs::read_to_string(dir.0.join(KEY_FILE)).unwrap()).unwrap();
    assert_eq!(key.public_key_der(), csr_key, "cle de la CSR = cle gardee");
    assert_eq!(
        std::fs::read_to_string(dir.0.join(ENV_FILE)).unwrap(),
        "CIPHERA_AGENT_ROLE=node\n\
         CIPHERA_AGENT_CONTROL_ADDR=203.0.113.7:7443\n\
         CIPHERA_AGENT_SERVER_NAME=localhost\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [KEY_FILE, ENV_FILE, CERT_FILE, CA_FILE] {
            let mode = std::fs::metadata(dir.0.join(file))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{file}");
        }
    }
}

/// Mauvaise epingle : la poignee de main echoue avant toute requete HTTP,
/// aucun fichier n'est ecrit, aucune nouvelle tentative.
#[tokio::test]
async fn join_refuses_a_server_with_another_key() {
    let panel = Panel::start(Box::new(|_| Answer::new(500, "{}")));
    let dir = Dir::new("pin");
    let other = pki::Ca::generate("autre").unwrap();
    let mut other_cert = other.issue_server_cert(&["localhost".into()]).unwrap();
    let _ = other_cert.key_pem.take();
    let other_pin = pin_of(&pki::der_from_pem(&other_cert.cert_pem).unwrap());

    let (result, clock) = run(&dir.0, &panel.join_with_pin(&other_pin)).await;
    assert!(matches!(result, Err(JoinError::PinMismatch)), "{result:?}");
    assert!(panel.requests().is_empty(), "aucune requete emise");
    assert_eq!(panel.seen.lock().unwrap().connections, 1, "un seul essai");
    assert!(clock.waits.is_empty());
    assert!(dir.files().is_empty(), "aucun fichier ecrit");
}

/// 202, 429 et 503 font attendre : `Retry-After` suivi, au moins
/// `MIN_POLL_WAIT`, recul double jusqu'a `MAX_POLL_WAIT` ; la meme cle est
/// envoyee a chaque appel et gardee des le premier 202.
#[tokio::test]
async fn join_retries_on_202() {
    let signer = Signer::new();
    let id = signer.id;
    let mut script = vec![
        Answer::pending(2),
        Answer::new(429, r#"{"error":"rate_limited"}"#).retry_after(30),
        Answer::new(503, r#"{"error":"enroll_unavailable"}"#),
        Answer::pending(2),
        Answer::pending(2),
        Answer::pending(2),
    ]
    .into_iter();
    let panel = Panel::start(Box::new(move |r| {
        script.next().unwrap_or_else(|| signer.issue(r))
    }));
    let dir = Dir::new("retry");

    let (result, clock) = run(&dir.0, &panel.join()).await;
    assert_eq!(result.unwrap(), id);
    let s = Duration::from_secs;
    assert_eq!(MIN_POLL_WAIT, s(6));
    assert_eq!(MAX_POLL_WAIT, s(60));
    // 202 (2 s conseillees) : 6 s ; 429 (30 s) : 30 s, le recul vaut 12 s ;
    // 503 sans en-tete : 24 s ; puis 48 s et 60 s (plafond), 60 s.
    assert_eq!(clock.waits, [s(6), s(30), s(24), s(48), s(60), s(60)]);
    let requests = panel.requests();
    assert_eq!(requests.len(), 7);
    let keys: Vec<Vec<u8>> = requests
        .iter()
        .map(|r| {
            let body: serde_json::Value = serde_json::from_str(&r.body).unwrap();
            pki::csr_public_key(body["csr_pem"].as_str().unwrap()).unwrap()
        })
        .collect();
    assert!(keys.windows(2).all(|w| w[0] == w[1]), "une seule cle");
    assert!(Identity::load(&dir.0).is_ok());
}

/// Au-dela de la duree de vie du jeton et du delai de grace, abandon clair
/// (aucune attente qui depasserait l'echeance).
#[tokio::test]
async fn join_gives_up_after_the_token_lifetime_and_grace() {
    assert_eq!(
        GIVE_UP_AFTER,
        shared::join::JOIN_TOKEN_TTL + shared::join::ENROLL_GRACE
    );
    let panel = Panel::start(Box::new(|_| Answer::pending(2)));
    let dir = Dir::new("give-up");
    let (result, clock) = run(&dir.0, &panel.join()).await;
    assert!(matches!(result, Err(JoinError::GaveUp)), "{result:?}");
    assert!(clock.now <= GIVE_UP_AFTER, "{:?}", clock.now);
    assert!(clock.now + MAX_POLL_WAIT > GIVE_UP_AFTER, "{:?}", clock.now);
    assert_eq!(panel.requests().len(), clock.waits.len() + 1);
    // Cle gardee (la demande est liee a elle) avec l'empreinte du jeton,
    // pas de certificat.
    assert_eq!(dir.files(), [TOKEN_MARKER_FILE, KEY_FILE]);
    assert!(
        result.unwrap_err().to_string().contains("70 min"),
        "message clair"
    );

    // Un Retry-After au-dela de l'echeance : abandon sans attendre, avec la
    // vraie raison (pas « aucun certificat apres 70 min »).
    let panel = Panel::start(Box::new(|_| Answer::pending(100_000)));
    let dir = Dir::new("give-up-far");
    let (result, clock) = run(&dir.0, &panel.join()).await;
    let err = result.unwrap_err();
    assert!(matches!(err, JoinError::RetryBeyondDeadline), "{err:?}");
    assert!(err.to_string().contains("au-delà"), "{err}");
    assert!(!err.to_string().contains("70 min"), "{err}");
    assert!(clock.waits.is_empty());
    assert_eq!(panel.requests().len(), 1);
}

#[tokio::test]
async fn join_refuses_when_already_enrolled() {
    let panel = Panel::start(Box::new(|_| Answer::new(500, "{}")));
    let dir = Dir::new("enrolled");
    std::fs::write(dir.0.join(CERT_FILE), "deja la").unwrap();
    let (result, _) = run(&dir.0, &panel.join()).await;
    assert!(
        matches!(result, Err(JoinError::AlreadyEnrolled)),
        "{result:?}"
    );
    assert_eq!(panel.seen.lock().unwrap().connections, 0);
    assert_eq!(dir.files(), [CERT_FILE]);
}

/// Essai interrompu apres un 202 : la cle reste gardee avec l'empreinte du
/// jeton (jamais le jeton).
async fn keep_a_key_for(dir: &Path, token: &str) -> Vec<u8> {
    let panel = Panel::start(Box::new(|_| Answer::pending(100_000)));
    let (result, _) = run(dir, &panel.join_token(token)).await;
    assert!(
        matches!(result, Err(JoinError::RetryBeyondDeadline)),
        "{result:?}"
    );
    let marker = std::fs::read_to_string(dir.join(TOKEN_MARKER_FILE)).unwrap();
    assert!(!marker.contains(&token[3..]), "jamais le jeton en clair");
    let pem = std::fs::read_to_string(dir.join(KEY_FILE)).unwrap();
    pki::AgentKey::from_pem(&pem)
        .unwrap()
        .public_key_der()
        .to_vec()
}

fn csr_key(request: &Request) -> Vec<u8> {
    let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
    pki::csr_public_key(body["csr_pem"].as_str().unwrap()).unwrap()
}

/// Relance avec le meme jeton apres une reponse perdue : la cle gardee est
/// reprise, le panneau rend le meme certificat ; l'empreinte du jeton est
/// retiree une fois enrole.
#[tokio::test]
async fn join_resumes_with_the_kept_key() {
    let dir = Dir::new("resume");
    let kept = keep_a_key_for(&dir.0, TOKEN).await;
    let signer = Signer::new();
    let panel = Panel::start(Box::new(move |r| signer.issue(r)));
    let (result, _) = run(&dir.0, &panel.join()).await;
    result.unwrap();
    assert_eq!(csr_key(&panel.requests()[0]), kept);
    assert_eq!(dir.files(), [CERT_FILE, ENV_FILE, KEY_FILE, CA_FILE]);
}

/// Nouveau jeton apres une cle gardee pour un autre (deja certifiee par le
/// panneau, qui la refuse desormais) : une nouvelle cle est generee et
/// l'enrolement aboutit, au lieu d'un 403 sans fin.
#[tokio::test]
async fn join_with_a_new_token_does_not_reuse_a_key_kept_for_another() {
    let dir = Dir::new("new-token");
    let stale = keep_a_key_for(&dir.0, TOKEN).await;
    let signer = Signer::new();
    let id = signer.id;
    let refused_key = stale.clone();
    let panel = Panel::start(Box::new(move |r| {
        if csr_key(r) == refused_key {
            Answer::new(403, r#"{"error":"enroll_refused"}"#)
        } else {
            signer.issue(r)
        }
    }));
    let (result, _) = run(&dir.0, &panel.join_token(TOKEN_B)).await;
    assert_eq!(result.unwrap(), id);
    assert_ne!(csr_key(&panel.requests()[0]), stale);
    assert_eq!(Identity::load(&dir.0).unwrap().agent_id, id);
    assert_eq!(dir.files(), [CERT_FILE, ENV_FILE, KEY_FILE, CA_FILE]);
}

/// Apres un premier 202, une coupure du panneau (redemarrage) ne fait pas
/// abandonner : l'attente continue jusqu'a l'echeance du jeton.
#[tokio::test]
async fn join_keeps_waiting_through_network_errors_after_a_202() {
    let signer = Signer::new();
    let id = signer.id;
    let mut script = std::iter::once(Answer::pending(2))
        .chain(std::iter::repeat_with(Answer::hang_up).take(6))
        .collect::<Vec<_>>()
        .into_iter();
    let panel = Panel::start(Box::new(move |r| {
        script.next().unwrap_or_else(|| signer.issue(r))
    }));
    let dir = Dir::new("restart");
    let (result, clock) = run(&dir.0, &panel.join()).await;
    assert_eq!(result.unwrap(), id);
    let s = Duration::from_secs;
    assert_eq!(
        clock.waits,
        [s(6), s(12), s(24), s(48), s(60), s(60), s(60)]
    );
    assert_eq!(panel.requests().len(), 8);
}

/// Dossier de l'agent absent : cree (0700 sous Unix).
#[tokio::test]
async fn join_creates_a_missing_directory() {
    let signer = Signer::new();
    let panel = Panel::start(Box::new(move |r| signer.issue(r)));
    let root = Dir::new("absent");
    let dir = root.0.join("etc").join("ciphera-agent");
    let (result, _) = run(&dir, &panel.join()).await;
    result.unwrap();
    assert!(Identity::load(&dir).is_ok());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}

/// Panneau limite a TLS 1.2 : refuse (TLS 1.3 seul), aucune requete.
#[tokio::test]
async fn join_refuses_a_tls12_only_panel() {
    let panel = Panel::start_tls12(Box::new(|_| Answer::new(500, "{}")));
    let dir = Dir::new("tls12");
    let (result, _) = run(&dir.0, &panel.join()).await;
    assert!(
        matches!(result, Err(JoinError::Unreachable(_))),
        "{result:?}"
    );
    assert!(panel.requests().is_empty());
    assert!(dir.files().is_empty());
}

/// Reponse 200 demesuree (plus de 64 Kio) : refusee, rien d'autre que la
/// cle gardee.
#[tokio::test]
async fn join_refuses_an_oversized_answer() {
    let panel = Panel::start(Box::new(|_| Answer::new(200, &"x".repeat(70_000))));
    let dir = Dir::new("oversized");
    let (result, _) = run(&dir.0, &panel.join()).await;
    assert!(matches!(result, Err(JoinError::BadAnswer(_))), "{result:?}");
    assert_eq!(dir.files(), [TOKEN_MARKER_FILE, KEY_FILE]);
}

/// Autre refus 4xx : arret immediat avec le code du panneau, sans attente.
#[tokio::test]
async fn join_stops_on_other_client_errors() {
    let panel = Panel::start(Box::new(|_| {
        Answer::new(400, r#"{"error":"invalid_csr","message":"x"}"#)
    }));
    let dir = Dir::new("400");
    let (result, clock) = run(&dir.0, &panel.join()).await;
    match result {
        Err(JoinError::Rejected { status, code }) => {
            assert_eq!(status, 400);
            assert_eq!(code, "invalid_csr");
        }
        other => panic!("{other:?}"),
    }
    assert!(clock.waits.is_empty());
    assert_eq!(panel.requests().len(), 1);
    assert!(dir.files().is_empty());
}

/// Cle gardee, puis un serveur d'une autre cle : refus avant toute requete,
/// la cle gardee et son empreinte ne changent pas.
#[tokio::test]
async fn join_with_another_pin_leaves_the_kept_key() {
    let dir = Dir::new("pin-after-key");
    keep_a_key_for(&dir.0, TOKEN).await;
    let before = std::fs::read(dir.0.join(KEY_FILE)).unwrap();
    let marker = std::fs::read(dir.0.join(TOKEN_MARKER_FILE)).unwrap();
    let panel = Panel::start(Box::new(|_| Answer::new(500, "{}")));
    let other = Panel::start(Box::new(|_| Answer::new(500, "{}")));
    let (result, _) = run(&dir.0, &panel.join_with_pin(&other.pin)).await;
    assert!(matches!(result, Err(JoinError::PinMismatch)), "{result:?}");
    assert!(panel.requests().is_empty());
    assert_eq!(std::fs::read(dir.0.join(KEY_FILE)).unwrap(), before);
    assert_eq!(
        std::fs::read(dir.0.join(TOKEN_MARKER_FILE)).unwrap(),
        marker
    );
    assert_eq!(dir.files(), [TOKEN_MARKER_FILE, KEY_FILE]);
}

/// `agent.crt` en lien symbolique (meme pendant) : deja enrole, rien suivi.
#[cfg(unix)]
#[tokio::test]
async fn join_refuses_a_symlinked_agent_crt() {
    let panel = Panel::start(Box::new(|_| Answer::new(500, "{}")));
    let dir = Dir::new("crt-link");
    std::os::unix::fs::symlink(dir.0.join("absent"), dir.0.join(CERT_FILE)).unwrap();
    let (result, _) = run(&dir.0, &panel.join()).await;
    assert!(
        matches!(result, Err(JoinError::AlreadyEnrolled)),
        "{result:?}"
    );
    assert_eq!(panel.seen.lock().unwrap().connections, 0);
}

/// `agent.key` gardee remplacee par un lien symbolique (vers une autre cle) :
/// refusee sans suivre le lien, la cible n'est pas adoptee.
#[cfg(unix)]
#[tokio::test]
async fn join_does_not_follow_a_symlinked_agent_key() {
    let dir = Dir::new("key-link");
    keep_a_key_for(&dir.0, TOKEN).await;
    let other = Dir::new("key-link-target");
    let foreign = pki::AgentKey::generate().unwrap();
    std::fs::write(other.0.join("k.pem"), foreign.key_pem()).unwrap();
    std::fs::remove_file(dir.0.join(KEY_FILE)).unwrap();
    std::os::unix::fs::symlink(other.0.join("k.pem"), dir.0.join(KEY_FILE)).unwrap();
    let panel = Panel::start(Box::new(|_| Answer::new(500, "{}")));
    let (result, _) = run(&dir.0, &panel.join()).await;
    assert!(matches!(result, Err(JoinError::Key(_))), "{result:?}");
    assert!(panel.requests().is_empty());
}

/// Reponse 200 incoherente (certificat d'une autre cle, d'un autre
/// serveur, nom du lien qui injecterait une ligne dans agent.env) : refus,
/// aucun certificat ecrit.
#[tokio::test]
async fn join_refuses_an_inconsistent_answer() {
    let signer = Arc::new(Signer::new());
    let other_key = pki::AgentKey::generate().unwrap();
    let foreign = signer
        .ca
        .issue_agent_cert(signer.id, other_key.public_key_der())
        .unwrap()
        .cert_pem;
    let cases: Vec<(&str, Tamper)> = vec![
        (
            "autre cle",
            Box::new(move |v| v["cert_pem"] = foreign.clone().into()),
        ),
        (
            "autre serveur",
            Box::new(|v| v["server_id"] = ServerId::new().to_string().into()),
        ),
        (
            "nom injecte",
            Box::new(|v| v["link_server_name"] = "localhost\nCIPHERA_AGENT_ROLE=control".into()),
        ),
        (
            "nom en IP",
            Box::new(|v| v["link_server_name"] = "203.0.113.7".into()),
        ),
        (
            "adresse invalide",
            Box::new(|v| v["link_addr"] = "203.0.113.7:0".into()),
        ),
        (
            "CA etrangere",
            Box::new(|v| v["ca_pem"] = pki::Ca::generate("x").unwrap().cert_pem().into()),
        ),
    ];
    for (name, tamper) in cases {
        let signer = signer.clone();
        let panel = Panel::start(Box::new(move |r| {
            let answer = signer.issue(r);
            let mut v: serde_json::Value = serde_json::from_str(&answer.body).unwrap();
            tamper(&mut v);
            Answer::new(200, &v.to_string())
        }));
        let dir = Dir::new("bad-answer");
        let (result, _) = run(&dir.0, &panel.join()).await;
        assert!(
            matches!(result, Err(JoinError::BadAnswer(_))),
            "{name} : {result:?}"
        );
        assert_eq!(dir.files(), [TOKEN_MARKER_FILE, KEY_FILE], "{name}");
    }
}

/// Le jeton n'apparait ni dans les erreurs (Display, Debug), ni dans la
/// sortie du binaire, en succes comme en echec ; il ne passe jamais en
/// argument.
#[tokio::test]
async fn join_string_is_never_printed() {
    // Erreurs de la bibliotheque.
    let refused = Panel::start(Box::new(|_| {
        Answer::new(403, r#"{"error":"enroll_refused"}"#)
    }));
    let dir = Dir::new("print");
    let mut errors = Vec::new();
    let join_str = refused.join();
    let (result, _) = run(&dir.0, &join_str).await;
    let err = result.unwrap_err();
    assert!(matches!(err, JoinError::Refused), "{err:?}");
    assert!(dir.files().is_empty(), "403 : rien d'ecrit");
    errors.push(err);
    errors.push(
        run(&dir.0, &refused.join_with_pin(&"0".repeat(64)))
            .await
            .0
            .unwrap_err(),
    );
    let mangled = format!("{join_str}x");
    errors.push(run(&dir.0, &mangled).await.0.unwrap_err());
    errors.push(
        run(&dir.0, &join_str[..join_str.len() - 4])
            .await
            .0
            .unwrap_err(),
    );
    for err in &errors {
        assert_secret_free(&format!("{err} {err:?}"), &join_str);
    }
    let parsed = join::JoinString::parse(&join_str).unwrap();
    assert_secret_free(&format!("{parsed:?}"), &join_str);

    // Binaire : `--join-file`, `--join-stdin`, et refus de `--join <valeur>`.
    let bin = env!("CARGO_BIN_EXE_ciphera-agent");
    let file = dir.0.join("join.txt");
    std::fs::write(&file, format!("{join_str}\n")).unwrap();
    let agent_dir = Dir::new("print-bin");
    let out = std::process::Command::new(bin)
        .args(["join", "--join-file"])
        .arg(&file)
        .env("CIPHERA_AGENT_DIR", &agent_dir.0)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("refus"), "{text}");
    assert_secret_free(&text, &join_str);
    assert!(file.exists(), "le fichier de l'utilisateur est garde");

    let out = std::process::Command::new(bin)
        .args(["join", "--join", &join_str])
        .env("CIPHERA_AGENT_DIR", &agent_dir.0)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("--join-file"), "{text}");
    assert_secret_free(&text, &join_str);

    // Succes par l'entree standard.
    let signer = Signer::new();
    let id = signer.id;
    let ok = Panel::start(Box::new(move |r| signer.issue(r)));
    let join_ok = ok.join();
    let mut child = std::process::Command::new(bin)
        .args(["join", "--join-stdin"])
        .env("CIPHERA_AGENT_DIR", &agent_dir.0)
        // Hors root seulement : dossier de confiance du test (root ecrit
        // toujours dans /etc/ciphera-nodeop).
        .env(join::TRUST_DIR_ENV, trust_of(&agent_dir.0))
        // Proxy de l'environnement ignore (`no_proxy`) : sinon l'appel
        // partirait vers ce port ferme.
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("https_proxy", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(join_ok.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains(&id.to_string()), "{text}");
    assert_secret_free(&text, &join_ok);
    assert_eq!(Identity::load(&agent_dir.0).unwrap().agent_id, id);
    assert_eq!(
        std::fs::read_to_string(trust_of(&agent_dir.0).join(nodeop::SERVER_ID_FILE)).unwrap(),
        format!(
            "{id}
"
        )
    );
}

/// Le client epingle negocie l'echange hybride post-quantique avec un
/// serveur du meme fournisseur, et refuse de suivre une redirection.
#[tokio::test]
async fn pinned_client_negotiates_x25519mlkem768() {
    let panel = Panel::start(Box::new(|_| {
        let mut a = Answer::new(302, "");
        a.headers.push(("Location", "https://203.0.113.9/".into()));
        a
    }));
    let client = join::pinned_client(&panel.pin).unwrap();
    let res = client
        .get(format!("{}/x", panel.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 302, "redirection non suivie");
    let seen = panel.seen.lock().unwrap();
    assert_eq!(seen.groups, [Some(NamedGroup::X25519MLKEM768)]);
    drop(seen);
    assert!(join::pinned_client("pas-une-epingle").is_err());
}

/// Panneau injoignable : quelques essais espaces, puis abandon clair, sans
/// rien ecrire.
#[tokio::test]
async fn join_stops_when_the_panel_is_unreachable() {
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    let dir = Dir::new("unreachable");
    let join_str = join_string(&format!("https://{addr}"), &"ab".repeat(32), TOKEN);
    let (result, clock) = run(&dir.0, &join_str).await;
    let err = result.unwrap_err();
    assert!(matches!(err, JoinError::Unreachable(_)), "{err:?}");
    let s = Duration::from_secs;
    assert_eq!(clock.waits.len() as u32, join::MAX_NETWORK_FAILURES - 1);
    assert_eq!(clock.waits, [s(6), s(12), s(24), s(48)]);
    assert!(dir.files().is_empty());
    assert_secret_free(&format!("{err} {err:?}"), &join_str);
}

// --- ordres signes (revue T12, I2) -------------------------------------------

/// Le panneau rend la cle publique de ses ordres signes : `join` (root)
/// l'ecrit avec l'identifiant du serveur dans le dossier de confiance du
/// noeud (0755, fichiers 0644), avant `agent.crt`.
#[tokio::test]
async fn join_writes_the_ops_public_key_for_the_root_helper() {
    let (key, _) = shared::opsig::SigningKey::generate().unwrap();
    let text = key.public_key().to_text();
    let signer = Signer::with_ops_key(text.clone().into());
    let id = signer.id;
    let panel = Panel::start(Box::new(move |r| signer.issue(r)));
    let dir = Dir::new("ops-key");
    let trust = Dir::new("ops-trust");
    let trust_dir = trust.0.join("ciphera-nodeop");
    let mut clock = FakeClock::default();
    let joined = join::join_into(&dir.0, &trust_dir, &panel.join(), &mut clock)
        .await
        .unwrap();
    assert_eq!(joined.server_id, id);
    assert_eq!(
        std::fs::read_to_string(trust_dir.join(nodeop::OPS_PUB_FILE)).unwrap(),
        format!("{text}\n")
    );
    assert_eq!(
        std::fs::read_to_string(trust_dir.join(nodeop::SERVER_ID_FILE)).unwrap(),
        format!("{id}\n")
    );
    // Rien de plus dans le dossier de l'identite (celui du compte de l'agent).
    assert_eq!(dir.files(), [CERT_FILE, ENV_FILE, KEY_FILE, CA_FILE]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&trust_dir), 0o755);
        assert_eq!(mode(&trust_dir.join(nodeop::OPS_PUB_FILE)), 0o644);
        assert_eq!(mode(&trust_dir.join(nodeop::SERVER_ID_FILE)), 0o644);
    }
}

/// Panneau anterieur (pas de cle des ordres) : reponse refusee
/// (`MissingOpsKey`, suivi T12) avant toute ecriture ; ni identite, ni
/// confiance, et une confiance deja presente reste telle quelle (jamais
/// associee a une nouvelle identite).
#[tokio::test]
async fn join_refuses_a_response_without_ops_key() {
    for value in [None, Some(serde_json::Value::Null)] {
        let mut signer = Signer::without_ops_key();
        signer.ops_key = value.clone();
        let panel = Panel::start(Box::new(move |r| signer.issue(r)));
        let dir = Dir::new("no-ops-key");
        let trust_dir = trust_of(&dir.0);
        let mut clock = FakeClock::default();
        let err = join::join_into(&dir.0, &trust_dir, &panel.join(), &mut clock)
            .await
            .unwrap_err();
        assert!(
            matches!(err, JoinError::MissingOpsKey),
            "{value:?} : {err:?}"
        );
        assert!(
            err.to_string().contains("clé de signature des ordres"),
            "{err}"
        );
        assert_eq!(dir.files(), [TOKEN_MARKER_FILE, KEY_FILE], "{value:?}");
        assert!(!trust_dir.exists(), "{value:?}");
    }
}

/// Confiance laissee par une installation precedente (autre panneau, autre
/// serveur) : une jonction reussie remplace toujours `ops.pub` et
/// `server-id` (suivi T12), par renommage, sans fichier temporaire laisse.
#[tokio::test]
async fn join_replaces_stale_ops_key_and_server_id() {
    let (key, _) = shared::opsig::SigningKey::generate().unwrap();
    let text = key.public_key().to_text();
    let signer = Signer::with_ops_key(text.clone().into());
    let id = signer.id;
    let panel = Panel::start(Box::new(move |r| signer.issue(r)));
    let dir = Dir::new("stale-trust");
    let trust_dir = trust_of(&dir.0);
    std::fs::create_dir_all(&trust_dir).unwrap();
    let (stale, _) = shared::opsig::SigningKey::generate().unwrap();
    std::fs::write(
        trust_dir.join(nodeop::OPS_PUB_FILE),
        format!(
            "{}
",
            stale.public_key().to_text()
        ),
    )
    .unwrap();
    std::fs::write(
        trust_dir.join(nodeop::SERVER_ID_FILE),
        format!(
            "{}
",
            ServerId::new()
        ),
    )
    .unwrap();
    let mut clock = FakeClock::default();
    let joined = join::join_into(&dir.0, &trust_dir, &panel.join(), &mut clock)
        .await
        .unwrap();
    assert_eq!(joined.server_id, id);
    assert_eq!(
        std::fs::read_to_string(trust_dir.join(nodeop::OPS_PUB_FILE)).unwrap(),
        format!(
            "{text}
"
        )
    );
    assert_eq!(
        std::fs::read_to_string(trust_dir.join(nodeop::SERVER_ID_FILE)).unwrap(),
        format!(
            "{id}
"
        )
    );
    let mut names: Vec<String> = std::fs::read_dir(&trust_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, [nodeop::OPS_PUB_FILE, nodeop::SERVER_ID_FILE]);
}

/// Cle malformee : reponse refusee, rien d'ecrit (ni identite ni confiance).
#[tokio::test]
async fn join_refuses_a_malformed_ops_key() {
    for bad in [
        serde_json::json!("ed25519 AAAA"),
        serde_json::json!("rsa AAAA"),
        serde_json::json!(42),
        serde_json::json!(""),
    ] {
        let signer = Signer::with_ops_key(bad.clone());
        let panel = Panel::start(Box::new(move |r| signer.issue(r)));
        let dir = Dir::new("bad-ops-key");
        let trust = Dir::new("bad-ops-trust");
        let trust_dir = trust.0.join("ciphera-nodeop");
        let mut clock = FakeClock::default();
        let err = join::join_into(&dir.0, &trust_dir, &panel.join(), &mut clock)
            .await
            .unwrap_err();
        assert!(matches!(err, JoinError::BadAnswer(_)), "{bad} : {err:?}");
        assert!(!dir.0.join(CERT_FILE).exists(), "{bad}");
        assert!(!trust_dir.exists(), "{bad}");
    }
}

/// Dossier de confiance remplace par un lien : jamais suivi, enrolement
/// interrompu avant `agent.crt`.
#[cfg(unix)]
#[tokio::test]
async fn join_refuses_a_symlinked_trust_directory() {
    let (key, _) = shared::opsig::SigningKey::generate().unwrap();
    let signer = Signer::with_ops_key(key.public_key().to_text().into());
    let panel = Panel::start(Box::new(move |r| signer.issue(r)));
    let dir = Dir::new("ops-link");
    let trust = Dir::new("ops-link-trust");
    let elsewhere = trust.0.join("ailleurs");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let trust_dir = trust.0.join("ciphera-nodeop");
    std::os::unix::fs::symlink(&elsewhere, &trust_dir).unwrap();
    let mut clock = FakeClock::default();
    let err = join::join_into(&dir.0, &trust_dir, &panel.join(), &mut clock)
        .await
        .unwrap_err();
    assert!(matches!(err, JoinError::Io(..)), "{err:?}");
    assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    assert!(!dir.0.join(CERT_FILE).exists());
}
