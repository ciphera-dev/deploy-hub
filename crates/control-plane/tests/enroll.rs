//! Route publique d'enrolement `POST /v1/agents/enroll` (tache 7 de la
//! v0.2) : jeton de jonction consomme une fois, lie a la cle de la CSR,
//! refus identiques, demande au signataire root, releve de la reponse et
//! creation du serveur, limites de debit, exemption de la liste d'IP, et
//! ecoute reduite du port 8443 quand l'acces direct est ferme.
//! PostgreSQL requis (voir `common::database`).

mod common;

use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use common::TempDir;
use common::api::{Reply, Req, call};
use control_plane::agents::enroll;
use control_plane::agents::{certs, servers, signer};
use control_plane::http::enroll as enroll_http;
use control_plane::http::ip_allowlist::IpNet;
use control_plane::state::AppState;
use pki::Ca;
use serde_json::{Value, json};
use shared::ids::ServerId;
use uuid::Uuid;

const PUBLIC_IP: &str = "203.0.113.7";
const URL: &str = "/v1/agents/enroll";

/// Instance prete a enroler : CA (cle comprise, cote root), certificats du
/// panneau et du lien (SAN `203.0.113.7` et `localhost`), agent local inscrit
/// (son certificat dans son propre dossier), lien agent ouvert, IP publique
/// connue, proprietaire en base.
struct Inst {
    state: AppState,
    _pg: common::TestDb,
    ca: Ca,
    config: TempDir,
    data: TempDir,
    agent: TempDir,
    owner: Uuid,
}

async fn instance() -> Inst {
    let ca = Ca::generate("instance").unwrap();
    let config = TempDir::new();
    let data = TempDir::new();
    let agent = TempDir::new();
    for sub in ["ca", "tls", "agents"] {
        std::fs::create_dir_all(config.0.join(sub)).unwrap();
    }
    std::fs::write(config.0.join("ca/ca.crt"), ca.cert_pem()).unwrap();
    let key = config.0.join(certs::CA_KEY);
    std::fs::write(&key, ca.key_pem().as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    for (crt, key) in certs::OWN_CERTS {
        let mut b = ca
            .issue_server_cert(&[PUBLIC_IP.into(), "localhost".into()])
            .unwrap();
        std::fs::write(config.0.join(crt), &b.cert_pem).unwrap();
        std::fs::write(config.0.join(key), b.key_pem.take().unwrap().as_bytes()).unwrap();
    }
    let local_key = pki::AgentKey::generate().unwrap();
    let local = ca
        .issue_agent_cert(ServerId::new(), local_key.public_key_der())
        .unwrap();
    std::fs::write(agent.0.join(signer::AGENT_CERT), &local.cert_pem).unwrap();
    std::fs::write(config.0.join(servers::LOCAL_AGENT_CERT), &local.cert_pem).unwrap();

    let (mut state, pg) = common::state().await;
    let mut cfg = (*common::test_config_in(&config.0, &data.0)).clone();
    cfg.agent_link_bind = "0.0.0.0".parse().unwrap();
    cfg.public_ip = Some(PUBLIC_IP.parse().unwrap());
    state.cfg = Arc::new(cfg);
    let owner = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) \
         VALUES ($1, $2, 'x', 'owner', 'Test', now())",
    )
    .bind(owner)
    .bind(format!("owner-{}@example.com", owner.simple()))
    .execute(&state.db)
    .await
    .unwrap();
    Inst {
        state,
        _pg: pg,
        ca,
        config,
        data,
        agent,
        owner,
    }
}

/// Jeton cree comme par `POST /api/servers/join-tokens`.
struct Token {
    token: String,
    id: Uuid,
    server: ServerId,
}

impl Inst {
    async fn token(&self, name: &str) -> Token {
        let token = enroll::generate().unwrap();
        let mut conn = self.state.db.acquire().await.unwrap();
        let ins = enroll::insert(&mut conn, name, &token, Some(self.owner))
            .await
            .unwrap();
        Token {
            token: token.to_string(),
            id: ins.id,
            server: ins.server_id,
        }
    }

    async fn post_from(&self, peer: &str, token: &str, csr: &str) -> Reply {
        call(
            &self.state,
            "POST",
            URL,
            Req {
                peer: Some(peer),
                body: Some(json!({ "token": token, "csr_pem": csr })),
                ..Req::default()
            },
        )
        .await
    }

    async fn post(&self, token: &str, csr: &str) -> Reply {
        self.post_from("198.51.100.20:40000", token, csr).await
    }

    /// Passage du signataire root (`ciphera admin sign-requests`).
    async fn sign(&self) -> signer::SignReport {
        let _ = signer::seed_enrolled(&self.config.0, &self.agent.0);
        signer::sign_requests(&self.state.db, &self.config.0, &self.data.0)
            .await
            .unwrap()
    }

    fn request_file(&self, server: ServerId) -> std::path::PathBuf {
        self.data
            .0
            .join(signer::REQUESTS_DIR)
            .join(format!("{server}.json"))
    }

    fn deposited(&self, server: ServerId) -> Option<signer::CertRequest> {
        std::fs::read(self.request_file(server))
            .ok()
            .map(|b| serde_json::from_slice(&b).unwrap())
    }

    async fn scalar_i64(&self, sql: &str, id: Uuid) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
            .bind(id)
            .fetch_one(&self.state.db)
            .await
            .unwrap()
    }

    async fn servers_with_id(&self, id: ServerId) -> i64 {
        self.scalar_i64("SELECT count(*) FROM servers WHERE id = $1", id.0)
            .await
    }

    async fn audits(&self, action: &str) -> Vec<Value> {
        sqlx::query_scalar("SELECT detail FROM audit_events WHERE action = $1 ORDER BY at")
            .bind(action)
            .fetch_all(&self.state.db)
            .await
            .unwrap()
    }

    /// Tout le journal d'audit, en texte.
    async fn audit_text(&self) -> String {
        let rows: Vec<(String, Option<Value>)> =
            sqlx::query_as("SELECT action, detail FROM audit_events")
                .fetch_all(&self.state.db)
                .await
                .unwrap();
        format!("{rows:?}")
    }
}

fn csr() -> (pki::AgentKey, String) {
    let key = pki::AgentKey::generate().unwrap();
    let csr = key.csr_pem().unwrap();
    (key, csr)
}

/// Enrolement complet : 202 et demande deposee, signature root, releve,
/// puis 200 avec le certificat.
async fn enrolled(inst: &Inst, t: &Token, csr: &str) -> Reply {
    let r = inst.post(&t.token, csr).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let report = inst.sign().await;
    assert_eq!(report.signed, vec![t.server.to_string()], "{report:?}");
    let r = inst.post(&t.token, csr).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    r
}

/// Le premier appel consomme le jeton, lie la cle et depose la demande
/// (202) ; le signataire signe ; la releve cree le serveur ; le sondage
/// suivant rend le certificat, la CA et l'adresse du lien.
#[tokio::test]
async fn enroll_then_poll_returns_the_certificate() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (key, csr) = csr();
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(r.json(), json!({ "retry_after_secs": 2 }));
    assert_eq!(r.headers.get("retry-after").unwrap(), "2");
    let request = inst.deposited(t.server).expect("demande deposee");
    assert_eq!(request.usage, signer::Usage::Enroll);
    assert_eq!(request.server_id, Some(t.server));
    assert_eq!(request.join_token_id, Some(t.id));
    let fp = pki::fingerprint_sha256(key.public_key_der());
    assert_eq!(request.public_key_sha256, fp);
    let raw = std::fs::read_to_string(inst.request_file(t.server)).unwrap();
    assert!(!raw.contains(&t.token), "jamais le jeton dans la demande");
    let (used, spki): (bool, Option<String>) =
        sqlx::query_as("SELECT used_at IS NOT NULL, spki_sha256 FROM join_tokens WHERE id = $1")
            .bind(t.id)
            .fetch_one(&inst.state.db)
            .await
            .unwrap();
    assert!(used);
    assert_eq!(spki.as_deref(), Some(fp.as_str()));

    let report = inst.sign().await;
    assert_eq!(report.signed, vec![t.server.to_string()], "{report:?}");
    assert_eq!(enroll::collect_enrollments(&inst.state).await.unwrap(), 1);
    assert_eq!(enroll::collect_enrollments(&inst.state).await.unwrap(), 0);
    let (name, kind, role, fingerprint): (String, String, String, String) =
        sqlx::query_as("SELECT name, kind, role, cert_fingerprint FROM servers WHERE id = $1")
            .bind(t.server)
            .fetch_one(&inst.state.db)
            .await
            .unwrap();
    assert_eq!(
        (name.as_str(), kind.as_str(), role.as_str()),
        ("web-1", "remote", "node")
    );

    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.cache_control.as_deref(), Some("no-store"));
    let body = r.json();
    assert_eq!(body["server_id"], t.server.to_string());
    assert_eq!(body["link_addr"], format!("{PUBLIC_IP}:7443"));
    assert_eq!(body["link_server_name"], "localhost");
    assert_eq!(body["ca_pem"], inst.ca.cert_pem());
    let der = pki::der_from_pem(body["cert_pem"].as_str().unwrap()).unwrap();
    assert_eq!(pki::agent_id_from_cert(&der), Some(t.server));
    assert_eq!(pki::public_key_der(&der).unwrap(), key.public_key_der());
    assert_eq!(pki::fingerprint_sha256(&der), fingerprint);
    // Cle publique des ordres signes (revue T12, I2) : celle du signataire
    // du plan de controle, ecrite en root par `ciphera-agent join`.
    let signer = inst.state.ops_signer.as_ref().unwrap();
    assert_eq!(body["ops_public_key"], signer.public_key_text());
    assert!(shared::opsig::PublicKey::parse(body["ops_public_key"].as_str().unwrap()).is_some());

    let enrolled = inst.audits("server.enroll").await;
    assert_eq!(enrolled.len(), 1);
    assert_eq!(enrolled[0]["server_id"], t.server.to_string());
    assert_eq!(enrolled[0]["name"], "web-1");
    assert_eq!(inst.audits("server.join_token.use").await.len(), 1);
    let audit = inst.audit_text().await;
    assert!(
        !audit.contains(&t.token) && !audit.contains("BEGIN"),
        "{audit}"
    );
}

/// Sans signataire des ordres (cle illisible au demarrage), l'enrolement
/// repond 503 `enroll_unavailable` avant toute lecture du jeton qui le
/// consommerait (suivi m1) : memes octets pour un jeton valide, un jeton
/// bidon et une CSR invalide ; aucun jeton consomme, aucune demande
/// deposee, aucun audit. La cle revenue, le meme jeton s'enrole.
#[tokio::test]
async fn enroll_without_ops_signer_is_unavailable_and_token_unused() {
    let mut inst = instance().await;
    let signer = inst.state.ops_signer.take();
    let t = inst.token("web-1").await;
    let (_, csr) = csr();

    let valid = inst.post(&t.token, &csr).await;
    assert_eq!(valid.status, 503, "{}", valid.raw);
    assert_eq!(valid.code(), "enroll_unavailable");
    let bogus = inst.post("cj_x", &csr).await;
    assert_eq!((bogus.status, &bogus.raw), (503, &valid.raw), "jeton bidon");
    let bad_csr = inst.post(&t.token, "pas une CSR").await;
    assert_eq!((bad_csr.status, &bad_csr.raw), (503, &valid.raw), "CSR");
    let used: i64 = inst
        .scalar_i64(
            "SELECT count(*) FROM join_tokens WHERE id = $1 AND used_at IS NOT NULL",
            t.id,
        )
        .await;
    assert_eq!(used, 0, "jeton intact");
    assert!(inst.deposited(t.server).is_none(), "aucune demande deposee");
    assert!(inst.audits("server.join_token.use").await.is_empty());

    inst.state.ops_signer = signer;
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 202, "cle revenue : {}", r.raw);
}

/// Reponse perdue, commande relancee avec la meme cle : meme certificat,
/// un seul serveur ; pas de nouvelle demande au signataire tant qu'une
/// demande recente attend.
#[tokio::test]
async fn replay_with_same_key_returns_same_certificate_and_one_server() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    let first = inst.deposited(t.server).unwrap().request_id;
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    assert_eq!(
        inst.deposited(t.server).unwrap().request_id,
        first,
        "demande recente : pas de second depot"
    );
    let report = inst.sign().await;
    assert_eq!(report.signed.len(), 1, "{report:?}");
    // Sondage avant la releve : le serveur est cree au passage.
    let a = inst.post(&t.token, &csr).await;
    assert_eq!(a.status, 200, "{}", a.raw);
    let b = inst.post(&t.token, &csr).await;
    assert_eq!(b.status, 200, "{}", b.raw);
    assert_eq!(a.json()["cert_pem"], b.json()["cert_pem"]);
    assert_eq!(enroll::collect_enrollments(&inst.state).await.unwrap(), 0);
    assert_eq!(inst.servers_with_id(t.server).await, 1);
    assert_eq!(inst.audits("server.enroll").await.len(), 1);
    assert_eq!(inst.audits("server.join_token.use").await.len(), 1);
    assert!(inst.deposited(t.server).is_none(), "aucun nouveau depot");
}

/// Meme jeton, autre cle : refuse, sans nouvelle demande, la premiere cle
/// garde le jeton.
#[tokio::test]
async fn replay_with_other_key_is_refused() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (first, csr_a) = csr();
    let (_, csr_b) = csr();
    assert_eq!(inst.post(&t.token, &csr_a).await.status, 202);
    std::fs::remove_file(inst.request_file(t.server)).unwrap();
    let r = inst.post(&t.token, &csr_b).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "enroll_refused");
    assert!(inst.deposited(t.server).is_none());
    let spki: Option<String> =
        sqlx::query_scalar("SELECT spki_sha256 FROM join_tokens WHERE id = $1")
            .bind(t.id)
            .fetch_one(&inst.state.db)
            .await
            .unwrap();
    assert_eq!(spki, Some(pki::fingerprint_sha256(first.public_key_der())));
    // Apres emission aussi. La demande retiree plus haut est redeposee au
    // prochain appel (delai de redepot ecoule, simule).
    inst.state.enrollments.forget(t.server);
    let _ = enrolled(&inst, &t, &csr_a).await;
    let r = inst.post(&t.token, &csr_b).await;
    assert_eq!(r.status, 403, "{}", r.raw);
}

/// Jeton expire sans utilisation : meme reponse qu'un jeton inconnu, sans
/// consommation.
#[tokio::test]
async fn expired_token_is_refused_like_unknown() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    sqlx::query(
        "UPDATE join_tokens SET created_at = now() - interval '2 hours', \
         expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(t.id)
    .execute(&inst.state.db)
    .await
    .unwrap();
    let (_, csr) = csr();
    let expired = inst.post(&t.token, &csr).await;
    let unknown = inst.post(&enroll::generate().unwrap(), &csr).await;
    assert_eq!(expired.status, 403);
    assert_eq!(expired.bytes, unknown.bytes);
    assert!(inst.deposited(t.server).is_none());
    let used: bool =
        sqlx::query_scalar("SELECT used_at IS NOT NULL FROM join_tokens WHERE id = $1")
            .bind(t.id)
            .fetch_one(&inst.state.db)
            .await
            .unwrap();
    assert!(!used, "jeton expire jamais consomme");
}

/// Inconnu, expire, lie a une autre cle, mal forme : la meme reponse, octet
/// pour octet (statut, en-tetes de contenu, corps).
#[tokio::test]
async fn refusals_are_identical_for_unknown_expired_and_other_key() {
    let inst = instance().await;
    let (_, csr_a) = csr();
    let (_, csr_b) = csr();
    let bound = inst.token("a").await;
    assert_eq!(inst.post(&bound.token, &csr_a).await.status, 202);
    let expired = inst.token("b").await;
    sqlx::query(
        "UPDATE join_tokens SET created_at = now() - interval '2 hours', \
         expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(expired.id)
    .execute(&inst.state.db)
    .await
    .unwrap();
    let replies = [
        inst.post(&enroll::generate().unwrap(), &csr_b).await,
        inst.post(&expired.token, &csr_b).await,
        inst.post(&bound.token, &csr_b).await,
        inst.post("cj_court", &csr_b).await,
    ];
    let shape = |r: &Reply| {
        (
            r.status,
            r.headers.get("content-type").cloned(),
            r.headers.get("content-length").cloned(),
            r.bytes.clone(),
        )
    };
    for r in &replies {
        assert_eq!(r.status, 403, "{}", r.raw);
        assert_eq!(shape(r), shape(&replies[0]));
    }
}

/// La CSR ne choisit rien : un SAN `urn:ciphera:agent:<autre>`, un sujet,
/// ou un champ `server_id` dans le corps ne changent pas l'identite, qui
/// vient du jeton.
#[tokio::test]
async fn csr_cannot_choose_the_server_identity() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let other = ServerId::new();
    let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.subject_alt_names = vec![rcgen::SanType::URI(
        rcgen::string::Ia5String::try_from(format!("urn:ciphera:agent:{other}")).unwrap(),
    )];
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, other.to_string());
    let forged = params.serialize_request(&kp).unwrap().pem().unwrap();

    // Champ inconnu dans le corps : refuse avant tout.
    let r = call(
        &inst.state,
        "POST",
        URL,
        Req {
            body: Some(
                json!({ "token": t.token, "csr_pem": forged, "server_id": other.to_string() }),
            ),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 400, "{}", r.raw);
    assert!(inst.deposited(t.server).is_none());

    let r = enrolled(&inst, &t, &forged).await;
    let der = pki::der_from_pem(r.json()["cert_pem"].as_str().unwrap()).unwrap();
    assert_eq!(pki::agent_id_from_cert(&der), Some(t.server));
    assert_eq!(r.json()["server_id"], t.server.to_string());
    assert_eq!(inst.servers_with_id(other).await, 0);
}

/// CSR invalide : 400, jeton intact.
#[tokio::test]
async fn invalid_csr_is_refused_before_the_token() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    let mut broken = csr.clone().into_bytes();
    let at = broken.len() / 2;
    broken[at] = if broken[at] == b'A' { b'B' } else { b'A' };
    for bad in [
        String::from_utf8(broken).unwrap(),
        "pas une CSR".to_string(),
        String::new(),
    ] {
        let r = inst.post(&t.token, &bad).await;
        assert_eq!(r.status, 400, "{}", r.raw);
        assert_eq!(r.code(), "invalid_csr");
    }
    let used: bool =
        sqlx::query_scalar("SELECT used_at IS NOT NULL FROM join_tokens WHERE id = $1")
            .bind(t.id)
            .fetch_one(&inst.state.db)
            .await
            .unwrap();
    assert!(!used);
    assert!(inst.deposited(t.server).is_none());
}

/// Corps de plus de 8 Kio : refuse.
#[tokio::test]
async fn oversized_body_is_refused() {
    let inst = instance().await;
    let r = call(
        &inst.state,
        "POST",
        URL,
        Req {
            bytes: Some((
                "application/json",
                format!(r#"{{"token":"cj_x","csr_pem":"{}"}}"#, "A".repeat(9 * 1024)).into_bytes(),
            )),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 413, "{}", r.raw);
}

/// Jeton dont le serveur a deja une ligne `servers` (jamais emis par ce
/// jeton) : refuse, aucune demande deposee.
#[tokio::test]
async fn token_of_an_already_registered_server_is_refused() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, 'autre', 'remote', 'node', 'AA')",
    )
    .bind(t.server)
    .execute(&inst.state.db)
    .await
    .unwrap();
    let (_, csr) = csr();
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    let unknown = inst.post(&enroll::generate().unwrap(), &csr).await;
    assert_eq!(r.bytes, unknown.bytes);
    assert!(inst.deposited(t.server).is_none(), "jamais de depot");
}

/// Jeton utilise : sondage accepte jusqu'a `expires_at + ENROLL_GRACE`,
/// refuse ensuite (meme cle), sans depot.
#[tokio::test]
async fn poll_is_accepted_until_the_grace_period_ends() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    std::fs::remove_file(inst.request_file(t.server)).unwrap();
    let shift = |secs: i64| {
        let db = inst.state.db.clone();
        let id = t.id;
        async move {
            sqlx::query(
                "UPDATE join_tokens SET created_at = now() - interval '3 hours', \
                 used_at = now() - interval '2 hours', \
                 expires_at = now() + make_interval(secs => $2) WHERE id = $1",
            )
            .bind(id)
            .bind(secs as f64)
            .execute(&db)
            .await
            .unwrap();
        }
    };
    // Expire depuis 5 min : encore dans le delai de grace, demande redeposee
    // (aucune demande en attente : la precedente a ete retiree).
    shift(-300).await;
    inst.state.enrollments.forget(t.server);
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert!(inst.deposited(t.server).is_some());
    std::fs::remove_file(inst.request_file(t.server)).unwrap();
    // Expire depuis plus de 10 min : refuse.
    shift(-(enroll::ENROLL_GRACE.as_secs() as i64) - 5).await;
    inst.state.enrollments.forget(t.server);
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert!(inst.deposited(t.server).is_none());
}

/// Une demande restee sans issue (refusee par le signataire, qui ne le dit
/// que dans son journal) est redeposee avec un nouvel identifiant apres le
/// delai d'attente.
#[tokio::test]
async fn unanswered_request_is_deposited_again_with_a_new_id() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    let first = inst.deposited(t.server).unwrap().request_id;
    std::fs::remove_file(inst.request_file(t.server)).unwrap();
    inst.state
        .enrollments
        .age(t.server, enroll::REDEPOSIT_AFTER);
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    let second = inst.deposited(t.server).expect("redeposee").request_id;
    assert_ne!(first, second);
}

/// Le certificat recu passe l'autorisation du lien agent.
#[tokio::test]
async fn enrolled_agent_connects_over_the_link() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    let r = enrolled(&inst, &t, &csr).await;
    let der = pki::der_from_pem(r.json()["cert_pem"].as_str().unwrap()).unwrap();
    assert!(
        servers::is_authorized(&inst.state.db, t.server, &pki::fingerprint_sha256(&der))
            .await
            .unwrap()
    );
}

/// Pendant une rotation de la CA, `ca_pem` porte la courante puis la
/// suivante.
#[tokio::test]
async fn ca_pem_includes_the_next_ca_during_a_rotation() {
    let inst = instance().await;
    let next = Ca::generate("suivante").unwrap();
    std::fs::write(inst.config.0.join("ca/ca-next.crt"), next.cert_pem()).unwrap();
    let next_key = inst.config.0.join(signer::CA_NEXT_KEY);
    std::fs::write(&next_key, next.key_pem().as_bytes()).unwrap();
    // Cle secrete lue par le signataire : proprietaire du processus et 0600
    // exiges (comme `ca.key` dans `instance`).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&next_key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    let r = enrolled(&inst, &t, &csr).await;
    let ca_pem = r.json()["ca_pem"].as_str().unwrap().to_string();
    let ders = pki::ders_from_pem(&ca_pem);
    assert_eq!(ders.len(), 2);
    assert_eq!(ders[0], pki::der_from_pem(inst.ca.cert_pem()).unwrap());
    assert_eq!(ders[1], pki::der_from_pem(next.cert_pem()).unwrap());
}

/// Nom pris entre-temps par un autre serveur : l'echec est marque et
/// audite une fois, sans boucle ; l'agent est refuse.
#[tokio::test]
async fn name_conflict_marks_the_enrollment_failed() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    assert_eq!(inst.sign().await.signed.len(), 1);
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, 'WEB-1', 'remote', 'node', 'BB')",
    )
    .bind(Uuid::new_v4())
    .execute(&inst.state.db)
    .await
    .unwrap();
    assert_eq!(enroll::collect_enrollments(&inst.state).await.unwrap(), 0);
    assert_eq!(enroll::collect_enrollments(&inst.state).await.unwrap(), 0);
    let failures = inst.audits("server.enroll.failure").await;
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["reason"], "name_taken");
    assert_eq!(inst.servers_with_id(t.server).await, 0);
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(inst.audits("server.enroll.failure").await.len(), 1);
}

/// Plus de 10 appels par minute depuis une meme IP : 429 ; une autre IP
/// passe.
#[tokio::test]
async fn rate_limited_after_10_per_minute() {
    let inst = instance().await;
    let (_, csr) = csr();
    let peer = "198.51.100.30:1000";
    for _ in 0..control_plane::http::public_limit::ENROLL_PER_IP {
        let r = inst.post_from(peer, "cj_x", &csr).await;
        assert_eq!(r.status, 403, "{}", r.raw);
    }
    let r = inst.post_from(peer, "cj_x", &csr).await;
    assert_eq!(r.status, 429, "{}", r.raw);
    assert!(r.retry_after.is_some());
    let r = inst.post_from("198.51.100.31:1000", "cj_x", &csr).await;
    assert_eq!(r.status, 403, "{}", r.raw);
}

/// Liste d'IP autorisees qui exclut l'agent : la route reste joignable
/// (le reste du panneau, lui, est refuse).
#[tokio::test]
async fn allowed_despite_ip_allowlist() {
    let inst = instance().await;
    let now = inst.state.clock.unix_secs();
    inst.state
        .ip_allowlist
        .set(now, vec![IpNet::parse("192.0.2.0/24").unwrap()]);
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let r = call(
        &inst.state,
        "GET",
        "/api/me",
        Req {
            peer: Some("198.51.100.20:40000"),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.code(), "ip_not_allowed");
}

// --- Tour de revue 1 ---

/// Deux appels simultanes, meme jeton, deux cles : un seul gagnant (202),
/// l'autre recoit le refus unique ; le jeton reste lie a la cle gagnante.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_claims_with_two_keys_leave_one_winner() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (key_a, csr_a) = csr();
    let (key_b, csr_b) = csr();
    let (a, b) = tokio::join!(
        inst.post_from("198.51.100.40:1000", &t.token, &csr_a),
        inst.post_from("198.51.100.41:1000", &t.token, &csr_b),
    );
    let mut statuses = [a.status, b.status];
    statuses.sort();
    assert_eq!(statuses, [202, 403], "{} / {}", a.raw, b.raw);
    let winner = if a.status == 202 { &key_a } else { &key_b };
    let spki: Option<String> =
        sqlx::query_scalar("SELECT spki_sha256 FROM join_tokens WHERE id = $1")
            .bind(t.id)
            .fetch_one(&inst.state.db)
            .await
            .unwrap();
    assert_eq!(spki, Some(pki::fingerprint_sha256(winner.public_key_der())));
    let loser = if a.status == 403 { &a } else { &b };
    assert_eq!(loser.code(), "enroll_refused");
}

/// Serveur revoque apres son enrolement : le sondage, meme avec la bonne
/// cle et dans le delai de grace, ne rend plus le certificat.
#[tokio::test]
async fn revoked_server_is_refused() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    let _ = enrolled(&inst, &t, &csr).await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(t.server.0)
        .execute(&inst.state.db)
        .await
        .unwrap();
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "enroll_refused");
}

/// Cle deja certifiee par un autre jeton : refus, et aucune demande deposee
/// (le signataire la refuserait de toute facon).
#[tokio::test]
async fn key_already_certified_is_refused() {
    let inst = instance().await;
    let first = inst.token("web-1").await;
    let (_, csr) = csr();
    let _ = enrolled(&inst, &first, &csr).await;
    let second = inst.token("web-2").await;
    let r = inst.post(&second.token, &csr).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "enroll_refused");
    assert!(inst.deposited(second.server).is_none());
}

/// Certificat servi seulement avec sa ligne `servers` : le sondage qui
/// trouve le certificat emis cree la ligne dans sa transaction (sans
/// attendre la releve) ; la releve qui marque l'echec en meme temps (ligne
/// du jeton verrouillee) fait refuser le sondage, sans ligne `servers`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn certificate_is_served_only_with_its_server_row() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    assert_eq!(inst.sign().await.signed.len(), 1);
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(inst.servers_with_id(t.server).await, 1);

    let t = inst.token("web-2").await;
    let (_, csr) = crate::csr();
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    assert_eq!(inst.sign().await.signed.len(), 1);
    // Releve concurrente qui marque l'echec, sous le verrou du jeton.
    let mut failing = inst.state.db.begin().await.unwrap();
    let holder_pid = backend_pid(&mut failing).await;
    sqlx::query("SELECT 1 FROM join_tokens WHERE id = $1 FOR UPDATE")
        .bind(t.id)
        .execute(&mut *failing)
        .await
        .unwrap();
    sqlx::query("UPDATE join_tokens SET cert_pem = NULL WHERE id = $1")
        .bind(t.id)
        .execute(&mut *failing)
        .await
        .unwrap();
    let release = async {
        wait_for_lock_waiter(&inst.state.db, holder_pid).await;
        failing.commit().await.unwrap();
    };
    let (r, ()) = tokio::join!(inst.post(&t.token, &csr), release);
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(inst.servers_with_id(t.server).await, 0);
}

/// Au-dela de `ENROLL_GLOBAL` echecs par minute pour l'instance, toutes
/// adresses confondues : 429 pour tout jeton qui ne peut pas aboutir, et
/// pour un corps illisible (aucun jeton a verifier).
#[tokio::test]
async fn rate_limited_globally_across_addresses() {
    use control_plane::http::public_limit::ENROLL_GLOBAL;
    let inst = instance().await;
    let (_, csr) = csr();
    for i in 0..ENROLL_GLOBAL {
        let peer = format!("198.51.{}.{}:1000", 100 + i / 200, 1 + i % 200);
        let r = inst.post_from(&peer, "cj_x", &csr).await;
        assert_eq!(r.status, 403, "{}", r.raw);
    }
    let r = inst.post_from("192.0.2.200:1000", "cj_x", &csr).await;
    assert_eq!(r.status, 429, "{}", r.raw);
    assert!(r.retry_after.is_some());
    // Corps illisible : 429 aussi (pas de jeton a verifier).
    let r = call(
        &inst.state,
        "POST",
        URL,
        Req {
            peer: Some("192.0.2.201:1000"),
            body: Some(json!({ "inconnu": true })),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 429, "{}", r.raw);
}

/// La reponse fichier d'un enrolement deja enregistre est retiree par le
/// signataire a son passage suivant ; celle qui n'est pas encore relevee
/// reste.
#[tokio::test]
async fn collected_enrollment_response_is_removed_by_the_signer() {
    let inst = instance().await;
    let response = |server: ServerId| {
        inst.data
            .0
            .join(signer::RESPONSES_DIR)
            .join(format!("{server}.crt"))
    };
    let first = inst.token("web-1").await;
    let (_, csr) = csr();
    let _ = enrolled(&inst, &first, &csr).await;
    assert!(response(first.server).exists());
    let second = inst.token("web-2").await;
    let (_, csr) = crate::csr();
    assert_eq!(inst.post(&second.token, &csr).await.status, 202);
    let report = inst.sign().await;
    assert_eq!(report.signed, vec![second.server.to_string()], "{report:?}");
    assert_eq!(
        report.collected,
        vec![first.server.to_string()],
        "{report:?}"
    );
    assert!(!response(first.server).exists());
    assert!(response(second.server).exists(), "pas encore relevee");
}

// --- Tour de revue 2 ---

/// Identifiant du processus serveur d'une transaction (`pg_backend_pid`).
async fn backend_pid(tx: &mut sqlx::Transaction<'static, sqlx::Postgres>) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut **tx)
        .await
        .unwrap()
}

/// Attend qu'une session de la base de test soit bloquee par la session
/// `holder_pid` (`pg_stat_activity`, `pg_blocking_pids`), sans delai
/// arbitraire.
async fn wait_for_lock_waiter(db: &sqlx::PgPool, holder_pid: i32) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock' \
               AND $1 = ANY(pg_blocking_pids(pid))",
        )
        .bind(holder_pid)
        .fetch_one(db)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "aucune session en attente de verrou"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Transaction qui tient le verrou du jeton `t` (emis) et cree sa ligne
/// `servers`, comme la releve ou un sondage concurrent ; non validee. Rendue
/// avec l'identifiant de son processus serveur.
async fn holder_creating_the_server(
    inst: &Inst,
    t: &Token,
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let cert_pem: String = sqlx::query_scalar("SELECT cert_pem FROM join_tokens WHERE id = $1")
        .bind(t.id)
        .fetch_one(&inst.state.db)
        .await
        .unwrap();
    let fingerprint = pki::fingerprint_sha256(&pki::der_from_pem(&cert_pem).unwrap());
    let mut holder = inst.state.db.begin().await.unwrap();
    let pid = backend_pid(&mut holder).await;
    sqlx::query("SELECT 1 FROM join_tokens WHERE id = $1 FOR UPDATE")
        .bind(t.id)
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, 'web-1', 'remote', 'node', $2)",
    )
    .bind(t.server.0)
    .bind(fingerprint)
    .execute(&mut *holder)
    .await
    .unwrap();
    (holder, pid)
}

/// Sondage bloque par la releve qui cree la ligne `servers` : apres le
/// verrou, il voit la ligne (pas de doublon, pas de 500) et rend 200.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn poll_waiting_for_the_collector_sees_the_new_server_row() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    assert_eq!(inst.sign().await.signed.len(), 1);
    let (holder, holder_pid) = holder_creating_the_server(&inst, &t).await;
    let release = async {
        wait_for_lock_waiter(&inst.state.db, holder_pid).await;
        holder.commit().await.unwrap();
    };
    let (r, ()) = tokio::join!(inst.post(&t.token, &csr), release);
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(inst.servers_with_id(t.server).await, 1);
    assert!(inst.audits("server.enroll.failure").await.is_empty());
}

/// Releve bloquee par le sondage qui cree la ligne `servers` : apres le
/// verrou, elle la voit (rien a faire), sans erreur ni echec marque.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn collector_waiting_for_the_poll_sees_the_new_server_row() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    assert_eq!(inst.post(&t.token, &csr).await.status, 202);
    assert_eq!(inst.sign().await.signed.len(), 1);
    let (holder, holder_pid) = holder_creating_the_server(&inst, &t).await;
    let release = async {
        wait_for_lock_waiter(&inst.state.db, holder_pid).await;
        holder.commit().await.unwrap();
    };
    let (collected, ()) = tokio::join!(enroll::collect_enrollments(&inst.state), release);
    assert_eq!(collected.unwrap(), 0);
    assert_eq!(inst.servers_with_id(t.server).await, 1);
    assert!(inst.audits("server.enroll.failure").await.is_empty());
    let r = inst.post(&t.token, &csr).await;
    assert_eq!(r.status, 200, "{}", r.raw);
}

/// Budget d'echecs de l'instance epuise par des jetons bidons venus de
/// nombreuses adresses : les jetons bidons restent refuses (429), un jeton
/// valide s'enrole quand meme.
#[tokio::test]
async fn valid_token_still_enrolls_when_the_failure_budget_is_exhausted() {
    use control_plane::http::public_limit::ENROLL_GLOBAL;
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr) = csr();
    for i in 0..ENROLL_GLOBAL {
        let peer = format!("198.51.100.{}:1000", 1 + i);
        let r = inst.post_from(&peer, "cj_x", &csr).await;
        assert_eq!(r.status, 403, "{}", r.raw);
    }
    let r = inst.post_from("192.0.2.200:1000", "cj_x", &csr).await;
    assert_eq!(r.status, 429, "{}", r.raw);
    let r = inst.post_from("192.0.2.50:1000", &t.token, &csr).await;
    assert_eq!(r.status, 202, "jeton valide : {}", r.raw);
    assert_eq!(inst.sign().await.signed.len(), 1);
    let r = inst.post_from("192.0.2.50:1000", &t.token, &csr).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let r = inst.post_from("192.0.2.201:1000", "cj_y", &csr).await;
    assert_eq!(r.status, 429, "jetons bidons toujours refuses : {}", r.raw);
}

/// Le signataire ne retire que `<uuid a tirets>.crt` portant le certificat
/// courant du serveur : nom non UUID, forme sans tirets, renouvellement en
/// attente (le fichier porte `next_cert_fingerprint`, pas
/// `cert_fingerprint`) et lien symbolique restent.
#[tokio::test]
async fn signer_keeps_responses_it_must_not_prune() {
    let inst = instance().await;
    let first = inst.token("web-1").await;
    let (_, csr) = csr();
    let _ = enrolled(&inst, &first, &csr).await;
    let dir = inst.data.0.join(signer::RESPONSES_DIR);
    let own = dir.join(format!("{}.crt", first.server));
    let current = std::fs::read(&own).unwrap();
    let not_uuid = dir.join("pas-un-uuid.crt");
    let simple = dir.join(format!("{}.crt", first.server.0.simple()));
    std::fs::write(&not_uuid, &current).unwrap();
    std::fs::write(&simple, &current).unwrap();
    // Renouvellement en attente : la reponse porte le certificat suivant
    // (`next_cert_fingerprint`), le serveur a encore l'actuel.
    let file_fingerprint = pki::fingerprint_sha256(
        &pki::der_from_pem(std::str::from_utf8(&current).unwrap()).unwrap(),
    );
    let pending = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint, next_cert_fingerprint) \
         VALUES ($1, 'web-x', 'remote', 'node', 'AA:BB', $2)",
    )
    .bind(pending)
    .bind(&file_fingerprint)
    .execute(&inst.state.db)
    .await
    .unwrap();
    let pending_file = dir.join(format!("{pending}.crt"));
    std::fs::write(&pending_file, &current).unwrap();
    #[cfg(unix)]
    {
        std::fs::rename(&own, dir.join("held.pem")).unwrap();
        std::os::unix::fs::symlink("held.pem", &own).unwrap();
    }

    let second = inst.token("web-2").await;
    let (_, other) = crate::csr();
    assert_eq!(inst.post(&second.token, &other).await.status, 202);
    let report = inst.sign().await;
    assert_eq!(report.signed, vec![second.server.to_string()], "{report:?}");
    assert!(not_uuid.exists(), "nom non UUID");
    assert!(simple.exists(), "UUID sans tirets");
    assert!(pending_file.exists(), "renouvellement en attente");
    #[cfg(unix)]
    {
        assert!(own.symlink_metadata().is_ok(), "lien symbolique");
        assert!(report.collected.is_empty(), "{report:?}");
    }
    #[cfg(not(unix))]
    assert_eq!(report.collected, vec![first.server.to_string()]);
}

// --- Tour de revue 3 ---

/// Sortie de tous les journaux `tracing` du binaire de test (comme
/// `tests/servers.rs`).
fn captured_logs() -> Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Sink(sink.clone()))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("abonne tracing");
        buf
    })
    .clone()
}

struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Lien agent en boucle locale (installation mono-serveur) : un jeton bidon
/// est refuse (403, compte) sans jamais voir le 503 ; un jeton valide recoit
/// 503, qui n'entame pas le budget d'echecs (panne de l'instance, revue
/// P10) ; seuls les jetons bidons l'epuisent (429 ensuite) ; une seule
/// ligne `error` par minute, sans jeton ni adresse.
#[tokio::test]
async fn loopback_link_keeps_bogus_tokens_bounded_and_logs_once() {
    use control_plane::http::public_limit::ENROLL_GLOBAL;
    let logs = captured_logs();
    let mut inst = instance().await;
    let mut cfg = (*inst.state.cfg).clone();
    cfg.agent_link_bind = "127.0.0.1".parse().unwrap();
    inst.state.cfg = Arc::new(cfg);
    let t = inst.token("web-1").await;
    let (_, csr) = csr();

    let r = inst.post_from("198.51.100.1:1000", "cj_x", &csr).await;
    assert_eq!(r.status, 403, "jeton bidon, lien ferme : {}", r.raw);
    for i in 1..ENROLL_GLOBAL {
        let peer = format!("198.51.101.{}:1000", i);
        let r = inst.post_from(&peer, &t.token, &csr).await;
        assert_eq!(r.status, 503, "jeton valide, lien ferme : {}", r.raw);
    }
    // Les 503 ne comptent pas : un jeton bidon est encore examine.
    let r = inst.post_from("192.0.2.200:1000", "cj_y", &csr).await;
    assert_eq!(r.status, 403, "503 hors du budget : {}", r.raw);
    // Les refus, eux, l'epuisent.
    for i in 2..ENROLL_GLOBAL {
        let peer = format!("198.51.102.{}:1000", i);
        let r = inst.post_from(&peer, "cj_z", &csr).await;
        assert_eq!(r.status, 403, "jeton bidon : {}", r.raw);
    }
    let r = inst.post_from("192.0.2.201:1000", "cj_w", &csr).await;
    assert_eq!(r.status, 429, "budget epuise par les refus : {}", r.raw);
    let r = inst.post_from("192.0.2.50:1000", &t.token, &csr).await;
    assert_eq!(r.status, 503, "jeton valide, budget epuise : {}", r.raw);

    let text = String::from_utf8_lossy(&logs.lock().unwrap()).into_owned();
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("ERROR") && l.contains("enrolement impossible"))
        .collect();
    assert_eq!(lines.len(), 1, "une ligne par minute au plus : {lines:#?}");
    assert!(lines[0].contains("(1 refus"), "{}", lines[0]);
    assert!(!text.contains(&t.token), "jeton journalise");
    assert!(!lines[0].contains("198.51.") && !lines[0].contains("192.0.2."));
    // Jeton intact : il pourra servir une fois le lien ouvert.
    let used: i64 = inst
        .scalar_i64(
            "SELECT count(*) FROM join_tokens WHERE id = $1 AND used_at IS NOT NULL",
            t.id,
        )
        .await;
    assert_eq!(used, 0);
}

// --- Ecoute reduite du port 8443 ---

fn free_port() -> SocketAddr {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap()
}

async fn listening(addr: SocketAddr) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(addr)).await,
        Ok(Ok(_))
    )
}

/// Attend que l'ecoute soit (ou ne soit plus) ouverte, au plus 30 s.
async fn wait_listening(addr: SocketAddr, open: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if listening(addr).await == open {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ecoute {} attendue",
            if open { "ouverte" } else { "fermee" }
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

struct Port {
    addr: SocketAddr,
    cert: common::Cert,
    direct: tokio::sync::watch::Sender<bool>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Drop for Port {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

/// Port 8443 de test : acces direct ferme (`direct` a faux), boucle de
/// releve et d'ouverture rapide (50 ms).
async fn port(inst: &Inst) -> Port {
    let addr = free_port();
    let cert = common::self_signed();
    // Comme `main` : fournisseur TLS commun avant l'ecoute HTTPS.
    shared::tls::install().expect("fournisseur TLS commun");
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        cert.cert_pem.clone().into_bytes(),
        cert.key_pem.clone().into_bytes(),
    )
    .await
    .unwrap();
    let (direct, direct_rx) = tokio::sync::watch::channel(false);
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let (open, open_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(enroll::run(
        inst.state.clone(),
        open,
        Duration::from_millis(50),
        stop_rx.clone(),
    ));
    tokio::spawn(enroll_http::serve_panel_port(
        addr,
        tls,
        control_plane::app::build_router(inst.state.clone()),
        enroll_http::listener_router(inst.state.clone()),
        direct_rx,
        open_rx,
        stop_rx,
    ));
    Port {
        addr,
        cert,
        direct,
        stop,
    }
}

/// Statut de `GET /api/health` sur le port, `None` si la tentative echoue
/// (port ferme un instant pendant le remplacement de l'ecoute).
async fn health_status(p: &Port) -> Option<u16> {
    common::try_tls_request(p.addr, &p.cert, "GET", "/api/health")
        .await
        .map(|r| r.status)
}

/// Acces direct ferme : l'ecoute s'ouvre tant qu'un jeton est utilisable
/// (en attente, ou utilise et dans le delai de grace), et se ferme ensuite.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enroll_listener_opens_with_a_pending_token_and_closes_after() {
    let inst = instance().await;
    let p = port(&inst).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!listening(p.addr).await, "aucun jeton : rien n'ecoute");
    let t = inst.token("web-1").await;
    wait_listening(p.addr, true).await;
    // Utilise puis expire depuis 5 min : encore ouverte (delai de grace).
    sqlx::query(
        "UPDATE join_tokens SET created_at = now() - interval '3 hours', \
         used_at = now() - interval '2 hours', expires_at = now() - interval '5 minutes' \
         WHERE id = $1",
    )
    .bind(t.id)
    .execute(&inst.state.db)
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(listening(p.addr).await, "delai de grace : ouverte");
    // Au-dela du delai de grace : fermee.
    sqlx::query("UPDATE join_tokens SET expires_at = now() - interval '11 minutes' WHERE id = $1")
        .bind(t.id)
        .execute(&inst.state.db)
        .await
        .unwrap();
    wait_listening(p.addr, false).await;
}

/// L'ecoute reduite ne sert que `POST /v1/agents/enroll` : 404 partout
/// ailleurs, sans redirection ; acces direct ouvert, c'est lui qui ecoute
/// sur le meme port (une seule ecoute a la fois).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enroll_listener_serves_only_the_enroll_route() {
    let inst = instance().await;
    let p = port(&inst).await;
    let _t = inst.token("web-1").await;
    wait_listening(p.addr, true).await;
    for (method, path) in [
        ("GET", "/api/health"),
        ("GET", "/"),
        ("GET", "/login"),
        ("POST", "/api/auth/login"),
        ("GET", "/v1/agents/enroll"),
        (
            "POST",
            "/v1/hooks/deploy/00000000-0000-0000-0000-000000000000",
        ),
    ] {
        let r = common::tls_request(p.addr, &p.cert, method, path).await;
        assert_eq!(r.status, 404, "{method} {path}");
        assert!(r.header("location").is_none(), "{method} {path}");
    }
    let r = common::tls_request(p.addr, &p.cert, "POST", URL).await;
    assert_eq!(r.status, 400, "route d'enrolement servie (corps vide)");

    // Acces direct rouvert : le panneau complet sur le meme port. Pendant le
    // remplacement, le port est ferme un instant (une seule ecoute a la
    // fois) : une tentative refusee ou coupee est reprise jusqu'au delai.
    p.direct.send(true).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if health_status(&p).await == Some(200) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "acces direct attendu"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Refermee : de nouveau l'ecoute reduite (un jeton est utilisable).
    p.direct.send(false).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if health_status(&p).await == Some(404) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "ecoute reduite attendue"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// IP publique proposee a l'enrolement (v0.2, tranche 2) : l'IPv4 publique
/// vue sur la requete qui rend le certificat, que la ligne `servers` vienne
/// du sondage ou de la releve ; jamais une adresse privee.
async fn public_ipv4(inst: &Inst, server: ServerId) -> Option<String> {
    sqlx::query_scalar("SELECT host(public_ipv4) FROM servers WHERE id = $1")
        .bind(server)
        .fetch_one(&inst.state.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn enrollment_suggests_the_observed_public_ipv4() {
    let inst = instance().await;
    // Ligne creee par le sondage.
    let t = inst.token("web-1").await;
    let (_, csr1) = csr();
    enrolled(&inst, &t, &csr1).await;
    assert_eq!(
        public_ipv4(&inst, t.server).await.as_deref(),
        Some("198.51.100.20")
    );
    // Ligne creee par la releve, avant le sondage qui rend le certificat.
    let t = inst.token("web-2").await;
    let (_, csr2) = csr();
    assert_eq!(inst.post(&t.token, &csr2).await.status, 202);
    assert_eq!(inst.sign().await.signed.len(), 1);
    assert_eq!(enroll::collect_enrollments(&inst.state).await.unwrap(), 1);
    assert_eq!(public_ipv4(&inst, t.server).await, None);
    let r = inst.post_from("198.51.100.21:40000", &t.token, &csr2).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        public_ipv4(&inst, t.server).await.as_deref(),
        Some("198.51.100.21")
    );
    // IP deja renseignee (par un administrateur) : jamais remplacee.
    let t = inst.token("web-4").await;
    let (_, csr4) = csr();
    assert_eq!(inst.post(&t.token, &csr4).await.status, 202);
    assert_eq!(inst.sign().await.signed.len(), 1);
    assert_eq!(enroll::collect_enrollments(&inst.state).await.unwrap(), 1);
    sqlx::query("UPDATE servers SET public_ipv4 = '192.0.2.50' WHERE id = $1")
        .bind(t.server)
        .execute(&inst.state.db)
        .await
        .unwrap();
    let r = inst.post_from("198.51.100.22:40000", &t.token, &csr4).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        public_ipv4(&inst, t.server).await.as_deref(),
        Some("192.0.2.50")
    );
    // Adresse privee : rien de propose.
    let t = inst.token("web-3").await;
    let (_, csr3) = csr();
    assert_eq!(
        inst.post_from("10.0.0.5:40000", &t.token, &csr3)
            .await
            .status,
        202
    );
    assert_eq!(inst.sign().await.signed.len(), 1);
    let r = inst.post_from("10.0.0.5:40000", &t.token, &csr3).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(public_ipv4(&inst, t.server).await, None);
}

/// Precision P02 : une IP publique effacee par un administrateur n'est pas
/// remise par un nouveau sondage du meme enrolement (certificat rendu de
/// nouveau, serveur deja enregistre).
#[tokio::test]
async fn cleared_public_ip_is_not_refilled_by_a_repeated_poll() {
    let inst = instance().await;
    let t = inst.token("web-1").await;
    let (_, csr1) = csr();
    enrolled(&inst, &t, &csr1).await;
    assert_eq!(
        public_ipv4(&inst, t.server).await.as_deref(),
        Some("198.51.100.20")
    );
    let changes = servers::Changes {
        public_ipv4: Some(None),
        ..servers::Changes::default()
    };
    servers::update(
        &inst.state.db,
        &inst.state.cfg,
        t.server,
        inst.owner,
        &changes,
    )
    .await
    .unwrap();
    assert_eq!(public_ipv4(&inst, t.server).await, None);
    let r = inst.post_from("198.51.100.23:40000", &t.token, &csr1).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(public_ipv4(&inst, t.server).await, None);
}
