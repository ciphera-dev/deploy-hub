//! Jetons de jonction des serveurs distants (`/api/servers/join-tokens…`) :
//! proprietaire seulement, confirmation renforcee, jeton montre une fois et
//! stocke hache, refus explicites (lien en boucle locale, IP publique
//! inconnue, famille d'adresse, nom, nombre de jetons), purge et etat.

mod common;

use std::io::Write;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use common::TempDir;
use common::api::{Reply, Req, call};
use control_plane::agents::enroll::{
    self, JOIN_TOKEN_PREFIX, MAX_PENDING_JOIN_TOKENS, has_usable_tokens, join_string,
    parse_join_string,
};
use control_plane::agents::opsign::{self, OpSigner};
use control_plane::auth::password;
use control_plane::cli::admin;
use control_plane::domain::domains::panel::Panel;
use control_plane::state::AppState;
use rcgen::PublicKeyData;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const CURL: &str = "curl --proto '=https' --tlsv1.2 -fsSL";

/// Mot de passe de test tire a l'execution (aucun secret dans le code).
static PASSWORD: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("essai-{}", Uuid::new_v4().simple()));
const PUBLIC_IP: &str = "203.0.113.7";
const URL: &str = "/api/servers/join-tokens";

type Session = (String, String);

async fn login(state: &AppState, role: &str) -> Session {
    let email = format!("{role}-{}@example.com", Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) VALUES ($1, $2, $3, $4, 'Test', now())",
    )
    .bind(Uuid::new_v4())
    .bind(&email)
    .bind(password::hash(&PASSWORD).unwrap())
    .bind(role)
    .execute(&state.db)
    .await
    .unwrap();
    let r = call(
        state,
        "POST",
        "/api/auth/login",
        Req {
            body: Some(json!({ "email": email, "password": PASSWORD.as_str() })),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    (r.token(), r.csrf())
}

async fn send(
    state: &AppState,
    s: &Session,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Reply {
    call(
        state,
        method,
        path,
        Req {
            cookie: Some(&s.0),
            csrf: Some(&s.1),
            body,
            ..Req::default()
        },
    )
    .await
}

async fn create(state: &AppState, s: &Session, name: &str) -> Reply {
    send(
        state,
        s,
        "POST",
        URL,
        Some(json!({ "name": name, "password": PASSWORD.as_str() })),
    )
    .await
}

async fn count(state: &AppState, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
        .fetch_one(&state.db)
        .await
        .unwrap()
}

/// Instance de test : `tls/panel.crt` ecrit dans un dossier temporaire, lien
/// agent ouvert (`0.0.0.0`), IP publique connue. Rend aussi l'epingle
/// attendue, calculee sur la cle de rcgen (independamment de `pki`).
struct Instance {
    state: AppState,
    _pg: common::TestDb,
    _dir: TempDir,
    pin: String,
}

async fn instance() -> Instance {
    let dir = TempDir::new();
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    std::fs::create_dir_all(dir.0.join("tls")).unwrap();
    std::fs::write(dir.0.join("tls").join("panel.crt"), ck.cert.pem()).unwrap();
    let pin = hex(&Sha256::digest(ck.signing_key.subject_public_key_info()));
    // Cle des ordres du service (`tls/ops-sign.key`), exigee par
    // `create-join-token`.
    OpSigner::load_or_create(&dir.0).unwrap();
    let (mut state, pg) = common::state().await;
    let mut cfg = (*state.cfg).clone();
    cfg.config_dir = dir.0.clone();
    cfg.agent_link_bind = "0.0.0.0".parse().unwrap();
    cfg.public_ip = Some(PUBLIC_IP.parse().unwrap());
    state.cfg = Arc::new(cfg);
    Instance {
        state,
        _pg: pg,
        _dir: dir,
        pin,
    }
}

fn reconfigure(state: &mut AppState, bind: &str, public_ip: Option<&str>) {
    let mut cfg = (*state.cfg).clone();
    cfg.agent_link_bind = bind.parse().unwrap();
    cfg.public_ip = public_ip.map(|ip| ip.parse::<IpAddr>().unwrap());
    state.cfg = Arc::new(cfg);
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Jeton en attente insere directement (sans passer par l'API).
async fn insert_token(state: &AppState, name: &str, extra: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO join_tokens (id, token_hash, server_name, expires_at, server_id) \
         VALUES ($1, $2, $3, now() + interval '1 hour', $4)",
    )
    .bind(id)
    .bind(Sha256::digest(id.as_bytes()).to_vec())
    .bind(name)
    .bind(Uuid::new_v4())
    .execute(&state.db)
    .await
    .unwrap();
    if !extra.is_empty() {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE join_tokens SET {extra} WHERE id = $1"
        )))
        .bind(id)
        .execute(&state.db)
        .await
        .unwrap();
    }
    id
}

async fn insert_server(state: &AppState, name: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) VALUES ($1, $2, 'remote', 'node', $3)",
    )
    .bind(id)
    .bind(name)
    .bind(id.to_string())
    .execute(&state.db)
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn owner_creates_a_join_token_once_shown() {
    let logs = captured_logs();
    let inst = instance().await;
    let state = &inst.state;
    let owner = login(state, "owner").await;
    tracing::info!("debut de la capture");
    let r = create(state, &owner, "web-1").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.cache_control.as_deref(), Some("no-store"));
    let body = r.json();
    let join = body["join"].as_str().unwrap();
    let command = body["command"].as_str().unwrap();
    // La commande ne contient plus la chaine : l'installeur la demande sans
    // echo (`--join-prompt`), la chaine reste a part dans `join`.
    assert_eq!(
        command,
        format!("{CURL} https://get.ciphera.ch/install.sh | sudo sh -s -- --join-prompt")
    );
    assert!(!command.contains(join));
    let (url, pin, token) = parse_join_string(join).expect("chaine de jonction lisible");
    assert_eq!(url, format!("https://{PUBLIC_IP}:8443"));
    // Epingle : SHA-256 de la cle publique du certificat du panneau.
    assert_eq!(pin, inst.pin);
    assert!(token.starts_with(JOIN_TOKEN_PREFIX));
    assert_eq!(token.len(), JOIN_TOKEN_PREFIX.len() + 43);

    // Seul le hache est stocke ; le jeton n'est dans aucune colonne, ni dans
    // l'audit.
    let id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let (hash, name, ttl): (Vec<u8>, String, f64) = sqlx::query_as(
        "SELECT token_hash, server_name, extract(epoch FROM expires_at - created_at)::float8 \
         FROM join_tokens WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(hash, Sha256::digest(token.as_bytes()).to_vec());
    assert_eq!(name, "web-1");
    assert!((ttl - 3600.0).abs() < 5.0, "{ttl}");
    // Secrets cherches : jeton (avec et sans prefixe), chaine de jonction
    // (avec et sans prefixe), commande.
    let secrets = [
        token.as_str(),
        &token[JOIN_TOKEN_PREFIX.len()..],
        join,
        &join["cj1_".len()..],
        command,
    ];
    for table in ["join_tokens", "audit_events"] {
        for secret in secrets {
            let found: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {table} t WHERE strpos(t::text, $1) > 0"
            )))
            .bind(secret)
            .fetch_one(&state.db)
            .await
            .unwrap();
            assert_eq!(found, 0, "secret en clair dans {table}");
        }
    }
    let logged = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("debut de la capture"), "capture inactive");
    for secret in secrets {
        assert!(!logged.contains(secret), "secret dans les journaux");
    }
    let detail: Value = sqlx::query_scalar(
        "SELECT detail FROM audit_events WHERE action = 'server.join_token.create'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(detail["server_name"], "web-1");
    assert_eq!(detail["token_id"], id.to_string());
    assert!(detail["expires_at"].is_string());

    // Etat : jamais le jeton ni son hache.
    let s = send(state, &owner, "GET", &format!("{URL}/{id}"), None).await;
    assert_eq!(s.status, 200, "{}", s.raw);
    assert_eq!(s.json()["status"], "pending");
    assert!(!s.raw.contains(&token[JOIN_TOKEN_PREFIX.len()..]));
    assert!(!s.raw.contains(&hex(&hash)));
}

#[tokio::test]
async fn admin_cannot_create_a_join_token() {
    let inst = instance().await;
    let state = &inst.state;
    let admin = login(state, "admin").await;
    let r = create(state, &admin, "web-1").await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    assert_eq!(count(state, "SELECT count(*) FROM join_tokens").await, 0);
    let id = insert_token(state, "web-2", "").await;
    let s = send(state, &admin, "GET", &format!("{URL}/{id}"), None).await;
    assert_eq!(s.status, 403, "{}", s.raw);
}

#[tokio::test]
async fn wrong_password_is_refused_and_audited() {
    let inst = instance().await;
    let state = &inst.state;
    let owner = login(state, "owner").await;
    let r = send(
        state,
        &owner,
        "POST",
        URL,
        Some(json!({ "name": "web-1", "password": "mauvais mot de passe" })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "invalid_credentials");
    assert_eq!(count(state, "SELECT count(*) FROM join_tokens").await, 0);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action = 'server.join_token.create.failure'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action = 'server.join_token.create'"
        )
        .await,
        0
    );
    // Mot de passe absent : 422, rien de cree.
    let missing = send(state, &owner, "POST", URL, Some(json!({ "name": "web-1" }))).await;
    assert_eq!(missing.status, 422, "{}", missing.raw);
    assert_eq!(count(state, "SELECT count(*) FROM join_tokens").await, 0);
}

#[tokio::test]
async fn refused_while_link_is_loopback() {
    let mut inst = instance().await;
    let owner = login(&inst.state, "owner").await;
    for bind in ["127.0.0.1", "::1"] {
        reconfigure(&mut inst.state, bind, Some(PUBLIC_IP));
        let r = create(&inst.state, &owner, "web-1").await;
        assert_eq!(r.status, 409, "{bind} : {}", r.raw);
        assert_eq!(r.code(), "link_not_reachable");
        assert!(
            r.json()["error"]["message"]
                .as_str()
                .unwrap()
                .contains("CIPHERA_AGENT_LINK_BIND")
        );
    }
    assert_eq!(
        count(&inst.state, "SELECT count(*) FROM join_tokens").await,
        0
    );
}

#[tokio::test]
async fn refused_while_public_ip_is_unknown() {
    let mut inst = instance().await;
    let owner = login(&inst.state, "owner").await;
    // Absente, ou inutilisable par un serveur distant.
    for ip in [None, Some("127.0.0.1"), Some("169.254.10.1"), Some("::1")] {
        reconfigure(&mut inst.state, "0.0.0.0", ip);
        let r = create(&inst.state, &owner, "web-1").await;
        assert_eq!(r.status, 409, "{ip:?} : {}", r.raw);
        assert_eq!(r.code(), "public_ip_unknown", "{ip:?}");
    }
    assert_eq!(
        count(&inst.state, "SELECT count(*) FROM join_tokens").await,
        0
    );
}

#[tokio::test]
async fn announced_ip_must_be_ipv4_and_covered_by_the_link() {
    let mut inst = instance().await;
    let owner = login(&inst.state, "owner").await;
    // IP publique IPv6 : l'acces direct n'ecoute qu'en IPv4.
    for bind in ["::", "0.0.0.0", "2001:db8::1"] {
        reconfigure(&mut inst.state, bind, Some("2001:db8::7"));
        let r = create(&inst.state, &owner, "web-1").await;
        assert_eq!(r.status, 409, "{bind} : {}", r.raw);
        assert_eq!(r.code(), "public_ip_not_ipv4", "{bind}");
        assert!(
            r.json()["error"]["message"]
                .as_str()
                .unwrap()
                .contains("CIPHERA_PUBLIC_IP")
        );
    }
    // Lien sur une IPv6 precise : il n'ecoute pas l'IPv4 annoncee.
    reconfigure(&mut inst.state, "2001:db8::1", Some(PUBLIC_IP));
    let r = create(&inst.state, &owner, "web-1").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "link_family_mismatch");
    assert_eq!(
        count(&inst.state, "SELECT count(*) FROM join_tokens").await,
        0
    );
    // `::` (double pile supposee) et IPv4 precise (derriere un NAT : IP
    // privee) : acceptes, l'URL vise l'IPv4 publique.
    for (n, bind) in ["::", "198.51.100.2", "0.0.0.0"].into_iter().enumerate() {
        reconfigure(&mut inst.state, bind, Some(PUBLIC_IP));
        let r = create(&inst.state, &owner, &format!("web-{n}")).await;
        assert_eq!(r.status, 201, "{bind} : {}", r.raw);
        let (url, _, _) = parse_join_string(r.json()["join"].as_str().unwrap()).unwrap();
        assert_eq!(url, format!("https://{PUBLIC_IP}:8443"));
    }
}

/// Sans cle de signature des ordres, un serveur enrole n'aurait pas la cle
/// publique des ordres (`ops_public_key` absent) : toute action root y
/// serait refusee jusqu'a un nouvel enrolement. Le jeton est donc refuse
/// avant d'etre cree (409 explicite, aucun essai de step-up consomme).
#[tokio::test]
async fn refused_without_ops_signing_key() {
    let mut inst = instance().await;
    let owner = login(&inst.state, "owner").await;
    let signer = inst.state.ops_signer.take();
    let r = create(&inst.state, &owner, "web-1").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "ops_signer_unavailable");
    assert_eq!(
        count(&inst.state, "SELECT count(*) FROM join_tokens").await,
        0
    );
    inst.state.ops_signer = signer;
    let r = create(&inst.state, &owner, "web-1").await;
    assert_eq!(r.status, 201, "{}", r.raw);
}

#[tokio::test]
async fn created_while_direct_access_is_closed() {
    let inst = instance().await;
    let state = &inst.state;
    // Domaine du panneau confirme : l'acces direct 8443 est ferme ; la
    // chaine vise toujours l'IPv4 publique et le port de l'acces direct.
    state.panel.set(Some(Panel {
        id: Uuid::new_v4(),
        host: "panel.example.com".into(),
        confirmed: true,
    }));
    assert!(!state.panel.listens_8443());
    let owner = login(state, "owner").await;
    let r = create(state, &owner, "web-1").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let (url, pin, _) = parse_join_string(r.json()["join"].as_str().unwrap()).unwrap();
    assert_eq!(url, format!("https://{PUBLIC_IP}:8443"));
    assert_eq!(pin, inst.pin);
}

#[tokio::test]
async fn server_names_are_checked() {
    let inst = instance().await;
    let state = &inst.state;
    let owner = login(state, "owner").await;
    // Forme et nom reserve : 422.
    let long = "x".repeat(65);
    for bad in [
        "", "   ", "local", "LOCAL", "Local", "web 1", "web/1", "é", "a\nb", ".", "..", "-x",
        "--join", ".web", "_web", &long,
    ] {
        let r = create(state, &owner, bad).await;
        assert_eq!(r.status, 422, "{bad:?} : {}", r.raw);
    }
    assert_eq!(count(state, "SELECT count(*) FROM join_tokens").await, 0);

    // Serveur distant actif : nom pris, sans tenir compte de la casse.
    let server = insert_server(state, "web-1").await;
    for taken in ["web-1", "WEB-1"] {
        let r = create(state, &owner, taken).await;
        assert_eq!(r.status, 409, "{taken} : {}", r.raw);
        assert_eq!(r.code(), "name_taken");
    }
    // Revoque : le nom est libre.
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(server)
        .execute(&state.db)
        .await
        .unwrap();
    let r = create(state, &owner, "Web-1").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    // Jeton en attente : nom pris.
    let r = create(state, &owner, "web-1").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "name_taken");
    // Jeton utilise en cours d'enrolement : nom toujours pris.
    insert_token(state, "db-1", "used_at = now()").await;
    let r = create(state, &owner, "DB-1").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    // Utilise sans aboutir : pris pendant le delai de grace, libre ensuite.
    let connecting = insert_token(
        state,
        "app-1",
        "created_at = now() - interval '2 hours', used_at = now() - interval '70 minutes', \
         expires_at = now() - interval '5 minutes'",
    )
    .await;
    let r = create(state, &owner, "app-1").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    sqlx::query("UPDATE join_tokens SET expires_at = now() - interval '11 minutes' WHERE id = $1")
        .bind(connecting)
        .execute(&state.db)
        .await
        .unwrap();
    let r = create(state, &owner, "app-1").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    // Jeton expire sans utilisation : nom libre.
    insert_token(
        state,
        "cache-1",
        "created_at = now() - interval '2 hours', expires_at = now() - interval '1 hour'",
    )
    .await;
    let r = create(state, &owner, " cache-1 ").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let name: String = sqlx::query_scalar("SELECT server_name FROM join_tokens WHERE id = $1")
        .bind(Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap())
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(name, "cache-1");
}

#[tokio::test]
async fn eleventh_pending_token_is_refused() {
    let inst = instance().await;
    let state = &inst.state;
    let owner = login(state, "owner").await;
    let mut ids = Vec::new();
    for n in 0..MAX_PENDING_JOIN_TOKENS {
        ids.push(insert_token(state, &format!("node-{n}"), "").await);
    }
    let r = create(state, &owner, "web-1").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "too_many_pending");
    // Un jeton utilise ne compte plus parmi les jetons en attente.
    sqlx::query("UPDATE join_tokens SET used_at = now() WHERE id = $1")
        .bind(ids[0])
        .execute(&state.db)
        .await
        .unwrap();
    let r = create(state, &owner, "web-1").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let r = create(state, &owner, "web-2").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "too_many_pending");
}

#[tokio::test]
async fn creation_purges_expired_tokens() {
    let inst = instance().await;
    let state = &inst.state;
    let owner = login(state, "owner").await;
    let cert = "-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----\n";
    // Expire depuis plus de 24 h : supprime.
    let old = insert_token(
        state,
        "old",
        "created_at = now() - interval '26 hours', expires_at = now() - interval '25 hours'",
    )
    .await;
    // Utilise dans la derniere minute avant l'expiration, expire depuis
    // 2 min, certificat emis : dans le delai de grace, certificat garde.
    let grace = insert_token(
        state,
        "grace",
        &format!(
            "created_at = now() - interval '62 minutes', expires_at = now() - interval '2 minutes', \
             used_at = now() - interval '150 seconds', issued_at = now() - interval '1 minute', \
             cert_pem = '{cert}'"
        ),
    )
    .await;
    // Expire depuis 1 h (au-dela du delai de grace), certificat emis :
    // garde, certificat vide.
    let recent = insert_token(
        state,
        "recent",
        &format!(
            "created_at = now() - interval '2 hours', expires_at = now() - interval '1 hour', \
             used_at = now() - interval '90 minutes', issued_at = now() - interval '89 minutes', \
             cert_pem = '{cert}'"
        ),
    )
    .await;
    // Pas expire, certificat emis : intact.
    let live = insert_token(
        state,
        "live",
        &format!("used_at = now(), issued_at = now(), cert_pem = '{cert}'"),
    )
    .await;
    let r = create(state, &owner, "web-1").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let rows: Vec<(Uuid, Option<String>)> =
        sqlx::query_as("SELECT id, cert_pem FROM join_tokens WHERE id = ANY($1)")
            .bind(vec![old, recent, live, grace])
            .fetch_all(&state.db)
            .await
            .unwrap();
    assert!(rows.iter().all(|(id, _)| *id != old), "jeton ancien garde");
    let get = |id| rows.iter().find(|(i, _)| *i == id).map(|(_, c)| c.clone());
    assert_eq!(get(recent), Some(None));
    assert_eq!(get(live), Some(Some(cert.to_string())));
    assert_eq!(get(grace), Some(Some(cert.to_string())));
}

#[tokio::test]
async fn usable_tokens_are_detected() {
    let inst = instance().await;
    let state = &inst.state;
    assert!(!has_usable_tokens(&state.db).await.unwrap());
    // Expire sans utilisation, ou emis : rien d'utilisable.
    let expired = insert_token(
        state,
        "a",
        "created_at = now() - interval '2 hours', expires_at = now() - interval '1 minute'",
    )
    .await;
    insert_token(state, "b", "used_at = now(), issued_at = now()").await;
    // Utilise, expire depuis 11 min : au-dela du delai de grace.
    insert_token(
        state,
        "c",
        "created_at = now() - interval '2 hours', used_at = now() - interval '20 minutes', \
         expires_at = now() - interval '11 minutes'",
    )
    .await;
    assert!(!has_usable_tokens(&state.db).await.unwrap());
    // Utilise, expire depuis 5 min, pas encore emis : utilisable.
    sqlx::query(
        "UPDATE join_tokens SET used_at = now() - interval '10 minutes', \
         expires_at = now() - interval '5 minutes' WHERE id = $1",
    )
    .bind(expired)
    .execute(&state.db)
    .await
    .unwrap();
    assert!(has_usable_tokens(&state.db).await.unwrap());
    sqlx::query("DELETE FROM join_tokens")
        .execute(&state.db)
        .await
        .unwrap();
    // En attente : utilisable.
    insert_token(state, "d", "").await;
    assert!(has_usable_tokens(&state.db).await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creations_respect_name_and_ceiling() {
    let inst = instance().await;
    let state = &inst.state;
    let a = login(state, "owner").await;
    let b = login(state, "owner").await;
    // Meme nom en meme temps : une seule creation.
    let (r1, r2) = tokio::join!(create(state, &a, "web-1"), create(state, &b, "web-1"));
    let mut statuses = [r1.status, r2.status];
    statuses.sort();
    assert_eq!(statuses, [201, 409], "{} / {}", r1.raw, r2.raw);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM join_tokens WHERE server_name = 'web-1'"
        )
        .await,
        1
    );
    // Neuvieme et dixieme en meme temps qu'un onzieme : le plafond tient.
    for n in 0..MAX_PENDING_JOIN_TOKENS - 2 {
        insert_token(state, &format!("node-{n}"), "").await;
    }
    let (r1, r2) = tokio::join!(create(state, &a, "web-2"), create(state, &b, "web-3"));
    let mut statuses = [r1.status, r2.status];
    statuses.sort();
    assert_eq!(statuses, [201, 409], "{} / {}", r1.raw, r2.raw);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM join_tokens WHERE used_at IS NULL AND expires_at > now()"
        )
        .await,
        MAX_PENDING_JOIN_TOKENS
    );
}

#[tokio::test]
async fn second_factor_is_required_when_the_account_has_one() {
    let inst = instance().await;
    let state = &inst.state;
    let owner = login(state, "owner").await;
    let (owner, totp) = enrol_totp(state, &owner).await;
    let r = create(state, &owner, "web-1").await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "second_factor_required");
    let r = send(
        state,
        &owner,
        "POST",
        URL,
        Some(json!({ "name": "web-1", "password": PASSWORD.as_str(), "code": "abcd-efgh" })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "invalid_code");
    assert_eq!(count(state, "SELECT count(*) FROM join_tokens").await, 0);
    away_from_step_boundary().await;
    let code = totp.generate(unix_now()).to_string();
    let r = send(
        state,
        &owner,
        "POST",
        URL,
        Some(json!({ "name": "web-1", "password": PASSWORD.as_str(), "code": code })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    // Code consomme : il ne resert pas.
    let r = send(
        state,
        &owner,
        "POST",
        URL,
        Some(json!({ "name": "web-2", "password": PASSWORD.as_str(), "code": code })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "invalid_code");
    assert_eq!(count(state, "SELECT count(*) FROM join_tokens").await, 1);
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Evite de calculer un code juste avant un changement de fenetre de 30 s.
async fn away_from_step_boundary() {
    let into = unix_now() % 30;
    if into >= 26 {
        tokio::time::sleep(std::time::Duration::from_secs(31 - into)).await;
    }
}

/// TOTP enrolee par l'API (comme `tests/deploy_hooks.rs`) ; renvoie la
/// session tournee et le generateur.
async fn enrol_totp(state: &AppState, s: &Session) -> (Session, totp_rs::Totp) {
    let start = send(
        state,
        s,
        "POST",
        "/api/me/mfa/totp/start",
        Some(json!({ "current_password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(start.status, 200, "{}", start.raw);
    let uri = start.json()["otpauth_uri"].as_str().unwrap().to_string();
    let secret = uri
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("secret="))
        .unwrap()
        .to_string();
    let totp = totp_rs::Builder::new()
        .with_secret(totp_rs::Secret::try_from_base32(&secret).unwrap())
        .with_skew(0)
        .build()
        .unwrap();
    away_from_step_boundary().await;
    let confirm = send(
        state,
        s,
        "POST",
        "/api/me/mfa/totp/confirm",
        Some(json!({ "code": totp.generate(unix_now()).to_string() })),
    )
    .await;
    assert_eq!(confirm.status, 200, "{}", confirm.raw);
    sqlx::query("UPDATE user_totp SET last_used_step = NULL")
        .execute(&state.db)
        .await
        .unwrap();
    ((confirm.token(), confirm.csrf()), totp)
}

/// Sortie de tous les journaux `tracing` du binaire de test (comme
/// `tests/auth_login.rs`).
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

#[tokio::test]
async fn status_goes_pending_then_expired() {
    let inst = instance().await;
    let state = &inst.state;
    let owner = login(state, "owner").await;
    let r = create(state, &owner, "web-1").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let created = r.json();
    let id = created["id"].as_str().unwrap().to_string();
    let path = format!("{URL}/{id}");
    let status = |r: Reply| {
        assert_eq!(r.status, 200, "{}", r.raw);
        r.json()
    };

    let s = status(send(state, &owner, "GET", &path, None).await);
    assert_eq!(s["status"], "pending");
    assert_eq!(s["expires_at"], created["expires_at"]);
    assert!(s["server_id"].is_null());

    // Expire sans utilisation.
    let set = |sql: &'static str| {
        let id = Uuid::parse_str(&id).unwrap();
        async move {
            sqlx::query(sql).bind(id).execute(&state.db).await.unwrap();
        }
    };
    set(
        "UPDATE join_tokens SET created_at = now() - interval '2 hours', \
         expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .await;
    let s = status(send(state, &owner, "GET", &path, None).await);
    assert_eq!(s["status"], "expired");

    // Utilise, certificat pas encore emis : en cours, jusqu'a 10 min apres
    // l'expiration.
    set(
        "UPDATE join_tokens SET used_at = now() - interval '5 minutes', \
         expires_at = now() - interval '5 minutes' WHERE id = $1",
    )
    .await;
    let s = status(send(state, &owner, "GET", &path, None).await);
    assert_eq!(s["status"], "connecting");
    set("UPDATE join_tokens SET expires_at = now() - interval '11 minutes' WHERE id = $1").await;
    let s = status(send(state, &owner, "GET", &path, None).await);
    assert_eq!(s["status"], "expired");

    // Serveur cree avec l'identifiant du jeton : pret.
    let server_id: Uuid = sqlx::query_scalar("SELECT server_id FROM join_tokens WHERE id = $1")
        .bind(Uuid::parse_str(&id).unwrap())
        .fetch_one(&state.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) VALUES ($1, 'web-1', 'remote', 'node', 'AB')",
    )
    .bind(server_id)
    .execute(&state.db)
    .await
    .unwrap();
    let s = status(send(state, &owner, "GET", &path, None).await);
    assert_eq!(s["status"], "ready");
    assert_eq!(s["server_id"], server_id.to_string());

    // Inconnu ou mal forme : 404.
    for unknown in [Uuid::new_v4().to_string(), "pas-un-uuid".to_string()] {
        let r = send(state, &owner, "GET", &format!("{URL}/{unknown}"), None).await;
        assert_eq!(r.status, 404, "{}", r.raw);
    }
}

#[test]
fn join_string_roundtrip() {
    let token = enroll::generate().unwrap();
    let pin = "ab".repeat(32);
    for url in ["https://203.0.113.7:8443", "https://[2001:db8::7]:9443"] {
        let join = join_string(url, &pin, &token);
        assert!(join.starts_with("cj1_"));
        let (u, p, t) = parse_join_string(&join).unwrap();
        assert_eq!(
            (u.as_str(), p.as_str(), t.as_str()),
            (url, pin.as_str(), token.as_str())
        );
    }
    // Deux jetons differents.
    assert_ne!(*enroll::generate().unwrap(), *token);
}

#[test]
fn parse_join_string_refuses_hostile_input() {
    use base64::Engine;
    use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
    let token = enroll::generate().unwrap();
    let pin = "0f".repeat(32);
    let wrap = |s: &str| format!("cj1_{}", URL_SAFE_NO_PAD.encode(s));
    let good = format!("https://203.0.113.7:8443\n{pin}\n{}", token.as_str());
    assert!(parse_join_string(&wrap(&good)).is_some());

    let long_token = format!("{}A", token.as_str());
    let other_prefix = token.replacen(JOIN_TOKEN_PREFIX, "dh_", 1);
    let bad_char = format!("{}*", &token[..token.len() - 1]);
    let mut hostile: Vec<String> = vec![
        String::new(),
        "cj1_".into(),
        "cj1".into(),
        "CJ1_".into(),
        wrap(&good).replacen("cj1_", "cj2_", 1),
        wrap(&good).replacen("cj1_", " cj1_", 1),
        format!("{} ", wrap(&good)),
        format!("{}\n", wrap(&good)),
        // Base64 avec remplissage, ou hors de l'alphabet base64url.
        format!("cj1_{}", URL_SAFE.encode(&good)),
        format!("cj1_{}", URL_SAFE.encode(format!("{good}x"))),
        format!("{}+", wrap(&good)),
        "cj1_!!!!".into(),
        "cj1_é".into(),
        // UTF-8 invalide une fois decode.
        format!("cj1_{}", URL_SAFE_NO_PAD.encode([0xff, 0xfe, 0xfd])),
        // Nombre de lignes.
        wrap(&format!("https://203.0.113.7:8443\n{pin}")),
        wrap(&format!("{good}\n")),
        wrap(&format!("{good}\nx")),
        wrap(&good.replace('\n', "\r\n")),
        // URL.
        wrap(&good.replace("https://", "http://")),
        wrap(&good.replace("https://203.0.113.7:8443", "https://203.0.113.7")),
        wrap(&good.replace("https://203.0.113.7:8443", "https://panel.example.com:8443")),
        wrap(&good.replace("https://203.0.113.7:8443", "https://203.0.113.7:8443/")),
        wrap(&good.replace("https://203.0.113.7:8443", "https://203.0.113.7:08443")),
        wrap(&good.replace("https://203.0.113.7:8443", "https://203.0.113.7:0")),
        wrap(&good.replace("https://203.0.113.7:8443", "https://203.0.113.7:99999")),
        wrap(&good.replace("https://203.0.113.7:8443", "https://2001:db8::7:8443")),
        wrap(&good.replace("https://203.0.113.7:8443", "https://[fe80::1%eth0]:8443")),
        wrap(&good.replace("https://203.0.113.7:8443", "https://u@203.0.113.7:8443")),
        wrap(&good.replace("https://203.0.113.7:8443", "HTTPS://203.0.113.7:8443")),
        // Epingle.
        wrap(&good.replace(&pin, &pin.to_uppercase())),
        wrap(&good.replace(&pin, &pin[..62])),
        wrap(&good.replace(&pin, &format!("{pin}00"))),
        wrap(&good.replace(&pin, &format!("{}zz", &pin[..62]))),
        wrap(&good.replace(&pin, &"0F:".repeat(32))),
        // Jeton.
        wrap(&good.replace(token.as_str(), "")),
        wrap(&good.replace(token.as_str(), &long_token)),
        wrap(&good.replace(token.as_str(), &other_prefix)),
        wrap(&good.replace(token.as_str(), &bad_char)),
        wrap(&good.replace(token.as_str(), &token[..token.len() - 1])),
        // Longueur.
        format!("cj1_{}", "A".repeat(10_000)),
        wrap(&format!("{good}{}", "\n".repeat(5000))),
    ];
    // Octets quelconques : aucune panique.
    for n in 0..=255u8 {
        hostile.push(format!("cj1_{}", URL_SAFE_NO_PAD.encode([n; 40])));
        let mut s = good.clone().into_bytes();
        let i = n as usize % s.len();
        s[i] = n;
        hostile.push(format!("cj1_{}", URL_SAFE_NO_PAD.encode(&s)));
    }
    for (i, input) in hostile.iter().enumerate() {
        let parsed = std::panic::catch_unwind(|| parse_join_string(input));
        let parsed = parsed.unwrap_or_else(|_| panic!("panique sur l'entree {i}"));
        // Les variantes octet par octet peuvent rester valides (meme octet).
        if i < hostile.len() - 512 {
            assert!(parsed.is_none(), "entree {i} acceptee : {input:?}");
        } else if let Some((u, p, t)) = parsed {
            assert!(u.starts_with("https://") && p.len() == 64 && t.starts_with(JOIN_TOKEN_PREFIX));
        }
    }
}

// --- `ciphera admin create-join-token` et `ciphera admin list-servers` -----

/// Jeton cree en ligne de commande (root) : memes controles et meme jeton
/// que la route, aucun acteur, audit `server.join_token.create.cli` sans
/// le jeton ; seule la chaine `cj1_...` est rendue.
#[tokio::test]
async fn cli_creates_an_audited_join_token() {
    let inst = instance().await;
    let state = &inst.state;
    let created = admin::create_join_token(&state.db, &state.cfg, " noeud-1 ")
        .await
        .unwrap();
    let join = created.join.as_str();
    assert!(join.starts_with("cj1_"), "{join}");
    assert!(
        join.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "une seule ligne sans espace : {join:?}"
    );
    let (url, pin, token) = parse_join_string(join).expect("chaine lisible");
    assert_eq!(url, format!("https://{PUBLIC_IP}:8443"));
    assert_eq!(pin, inst.pin);
    let row: (String, Option<Uuid>, Uuid, Vec<u8>) =
        sqlx::query_as("SELECT server_name, created_by, server_id, token_hash FROM join_tokens")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(row.0, "noeud-1");
    assert_eq!(row.1, None, "aucun compte : commande root");
    assert_eq!(row.2, created.server_id.0);
    assert_eq!(row.3, Sha256::digest(token.as_bytes()).to_vec());

    let audit: Vec<(Option<Uuid>, String, Value)> = sqlx::query_as(
        "SELECT actor_id, target, detail FROM audit_events \
         WHERE action = 'server.join_token.create.cli'",
    )
    .fetch_all(&state.db)
    .await
    .unwrap();
    assert_eq!(audit.len(), 1);
    let (actor, target, detail) = &audit[0];
    assert_eq!(*actor, None);
    assert_eq!(target, "join_token");
    assert_eq!(detail["server_name"], "noeud-1");
    assert_eq!(detail["server_id"], created.server_id.0.to_string());
    assert_eq!(detail["expires_at"], created.expires_at.as_str());
    let all = count(state, "SELECT count(*) FROM audit_events").await;
    assert_eq!(all, 1, "un seul evenement");
    let text = detail.to_string();
    assert!(!text.contains(&token), "jeton dans l'audit : {text}");
    assert!(!text.contains(join), "chaine dans l'audit : {text}");
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action = 'server.join_token.create'"
        )
        .await,
        0
    );
}

/// Sans cle des ordres lisible (`tls/ops-sign.key`), la ligne de commande
/// refuse comme le panneau (`ops_signer_unavailable`, meme message) : un
/// noeud enrole n'aurait pas la cle publique des ordres. Rien n'est cree ni
/// audite ; la cle revenue, le jeton est cree.
#[tokio::test]
async fn cli_join_token_requires_ops_key() {
    let inst = instance().await;
    let state = &inst.state;
    let key = state.cfg.config_dir.join(opsign::OPS_KEY_FILE);
    let saved = std::fs::read(&key).unwrap();
    std::fs::remove_file(&key).unwrap();
    let e = admin::create_join_token(&state.db, &state.cfg, "web-1")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("ops_signer_unavailable"), "{e}");
    assert!(e.contains(opsign::OPS_SIGNER_UNAVAILABLE), "{e}");
    // Fichier illisible (contenu invalide) : meme refus.
    std::fs::write(&key, b"pas une cle").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let e = admin::create_join_token(&state.db, &state.cfg, "web-1")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("ops_signer_unavailable"), "{e}");
    assert_eq!(count(state, "SELECT count(*) FROM join_tokens").await, 0);
    assert_eq!(count(state, "SELECT count(*) FROM audit_events").await, 0);

    std::fs::write(&key, &saved).unwrap();
    let created = admin::create_join_token(&state.db, &state.cfg, "web-1")
        .await
        .unwrap();
    assert!(created.join.starts_with("cj1_"));
}

/// Refus de la ligne de commande : nom, lien, IP, nom pris, plafond ; rien
/// n'est cree ni audite, et le message dit quoi corriger.
#[tokio::test]
async fn cli_join_token_refusals_create_nothing() {
    let mut inst = instance().await;
    for bad in ["", "local", "web 1", "-x", "--join"] {
        let e = admin::create_join_token(&inst.state.db, &inst.state.cfg, bad)
            .await
            .unwrap_err();
        assert!(
            e.to_string().contains("Nom du serveur") || e.to_string().contains("local"),
            "{bad:?} : {e}"
        );
    }
    reconfigure(&mut inst.state, "127.0.0.1", Some(PUBLIC_IP));
    let e = admin::create_join_token(&inst.state.db, &inst.state.cfg, "web-1")
        .await
        .unwrap_err();
    assert!(e.to_string().contains("CIPHERA_AGENT_LINK_BIND"), "{e}");
    reconfigure(&mut inst.state, "0.0.0.0", None);
    let e = admin::create_join_token(&inst.state.db, &inst.state.cfg, "web-1")
        .await
        .unwrap_err();
    assert!(e.to_string().contains("CIPHERA_PUBLIC_IP"), "{e}");
    reconfigure(&mut inst.state, "0.0.0.0", Some(PUBLIC_IP));

    insert_server(&inst.state, "web-1").await;
    let e = admin::create_join_token(&inst.state.db, &inst.state.cfg, "WEB-1")
        .await
        .unwrap_err();
    assert!(e.to_string().contains("déjà pris"), "{e}");
    for n in 0..MAX_PENDING_JOIN_TOKENS {
        insert_token(&inst.state, &format!("node-{n}"), "").await;
    }
    let e = admin::create_join_token(&inst.state.db, &inst.state.cfg, "web-2")
        .await
        .unwrap_err();
    assert!(e.to_string().contains("10 ajouts"), "{e}");
    assert_eq!(
        count(&inst.state, "SELECT count(*) FROM join_tokens").await,
        MAX_PENDING_JOIN_TOKENS
    );
    assert_eq!(
        count(&inst.state, "SELECT count(*) FROM audit_events").await,
        0
    );
}

/// `list-servers` : serveur local, noeud vu sur le lien, noeud jamais
/// connecte, noeud revoque ; une ligne par serveur, colonnes separees par
/// des tabulations, champs vides en `-`, caracteres de controle neutralises.
#[tokio::test]
async fn cli_lists_servers() {
    let inst = instance().await;
    let state = &inst.state;
    let local = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, cert_fingerprint, address, agent_version, last_seen_at) \
         VALUES ($1, 'local', 'local', $2, '127.0.0.1', '0.2.0', now())",
    )
    .bind(local)
    .bind(local.to_string())
    .execute(&state.db)
    .await
    .unwrap();
    let seen = insert_server(state, "noeud-1").await;
    sqlx::query(
        "UPDATE servers SET address = '198.51.100.20', agent_version = E'0.2.0\\t\\nx', \
         last_seen_at = '2026-12-08T10:00:00Z', created_at = now() + interval '1 second' WHERE id = $1",
    )
    .bind(seen)
    .execute(&state.db)
    .await
    .unwrap();
    let never = insert_server(state, "noeud-2").await;
    sqlx::query("UPDATE servers SET created_at = now() + interval '2 seconds' WHERE id = $1")
        .bind(never)
        .execute(&state.db)
        .await
        .unwrap();
    let revoked = insert_server(state, "noeud-3").await;
    sqlx::query(
        "UPDATE servers SET revoked_at = now(), created_at = now() + interval '3 seconds' WHERE id = $1",
    )
    .bind(revoked)
    .execute(&state.db)
    .await
    .unwrap();

    let rows = admin::list_servers(&state.db).await.unwrap();
    let text = admin::render_servers(&rows);
    let lines: Vec<Vec<&str>> = text.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(
        lines[0],
        [
            "ID",
            "NOM",
            "TYPE",
            "ROLE",
            "ETAT",
            "ADRESSE",
            "AGENT",
            "DERNIER_CONTACT"
        ]
    );
    assert_eq!(lines.len(), 5, "{text}");
    for l in &lines {
        assert_eq!(l.len(), 8, "{text}");
    }
    let local_s = local.to_string();
    let seen_s = seen.to_string();
    let never_s = never.to_string();
    let revoked_s = revoked.to_string();
    assert_eq!(
        lines[1][..5],
        [local_s.as_str(), "local", "local", "control", "vu"]
    );
    assert_eq!(
        lines[2],
        [
            seen_s.as_str(),
            "noeud-1",
            "remote",
            "node",
            "vu",
            "198.51.100.20",
            "0.2.0??x",
            "2026-12-08T10:00:00Z"
        ]
    );
    assert_eq!(
        lines[3],
        [
            never_s.as_str(),
            "noeud-2",
            "remote",
            "node",
            "en_attente",
            "-",
            "-",
            "-"
        ]
    );
    assert_eq!(
        lines[4][..5],
        [revoked_s.as_str(), "noeud-3", "remote", "node", "revoque"]
    );
}

/// Les deux commandes se lancent en root : refus sans rien ecrire sur la
/// sortie standard ni toucher a la base (avant meme de lire la
/// configuration).
#[cfg(unix)]
#[test]
fn cli_server_commands_require_root() {
    if rustix::process::geteuid().is_root() {
        eprintln!("test saute : lance en root");
        return;
    }
    for args in [
        &["admin", "create-join-token", "--name", "noeud-1"][..],
        &["admin", "list-servers"][..],
    ] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_ciphera"))
            .args(args)
            .env_clear()
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("se lance en root"), "{args:?} : {err}");
    }
}

// --- Liste, detail, renommage, drainage, revocation (tache 11) -------------

const SERVERS: &str = "/api/servers";

/// Serveur local insere directement (nom `local`, role `control`).
async fn insert_local(state: &AppState) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, cert_fingerprint, address, proto_version) \
         VALUES ($1, 'local', 'local', $2, '127.0.0.1', $3)",
    )
    .bind(id)
    .bind(id.to_string())
    .bind(i32::from(proto::PROTO_VERSION))
    .execute(&state.db)
    .await
    .unwrap();
    id
}

async fn server_column<T>(state: &AppState, id: Uuid, column: &str) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {column} FROM servers WHERE id = $1"
    )))
    .bind(id)
    .fetch_one(&state.db)
    .await
    .unwrap()
}

fn server(list: &Value, id: Uuid) -> &Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.to_string())
        .unwrap_or_else(|| panic!("serveur {id} absent : {list}"))
}

#[tokio::test]
async fn list_shows_local_and_remote_with_status() {
    let inst = instance().await;
    let state = &inst.state;
    let local = insert_local(state).await;
    let online = insert_server(state, "noeud-1").await;
    sqlx::query(
        "UPDATE servers SET address = '198.51.100.20', proto_version = $2, hostname = 'h1', \
         os = 'Debian 13', kernel = '6.12', arch = 'x86_64', agent_version = '0.2.0', \
         last_seen_at = now(), created_at = now() + interval '1 second' WHERE id = $1",
    )
    .bind(online)
    .bind(i32::from(proto::PROTO_VERSION))
    .execute(&state.db)
    .await
    .unwrap();
    let _rx = state.agents.attach_channel(shared::ids::ServerId(online));
    // Hors ligne malgre un `last_seen_at` recent : l'etat vient du registre.
    let old = insert_server(state, "noeud-2").await;
    sqlx::query(
        "UPDATE servers SET proto_version = 6, last_seen_at = now(), \
         created_at = now() + interval '2 seconds' WHERE id = $1",
    )
    .bind(old)
    .execute(&state.db)
    .await
    .unwrap();
    let draining = insert_server(state, "noeud-3").await;
    sqlx::query(
        "UPDATE servers SET draining_at = now(), created_at = now() + interval '3 seconds' WHERE id = $1",
    )
    .bind(draining)
    .execute(&state.db)
    .await
    .unwrap();
    let revoked = insert_server(state, "noeud-4").await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(revoked)
        .execute(&state.db)
        .await
        .unwrap();

    let viewer = login(state, "viewer").await;
    let r = send(state, &viewer, "GET", SERVERS, None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let list = r.json();
    let ids: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            local.to_string(),
            online.to_string(),
            old.to_string(),
            draining.to_string()
        ],
        "local d'abord, revoques a part"
    );
    let l = server(&list, local);
    assert_eq!(l["name"], "local");
    assert_eq!(l["kind"], "local");
    assert_eq!(l["role"], "control");
    assert_eq!(l["status"], "offline");
    assert_eq!(l["online"], false);
    assert_eq!(l["address"], "127.0.0.1");
    assert_eq!(l["hostname"], Value::Null);
    assert_eq!(l["outdated_agent"], false);
    let o = server(&list, online);
    assert_eq!(o["kind"], "remote");
    assert_eq!(o["role"], "node");
    assert_eq!(o["status"], "online");
    assert_eq!(o["online"], true);
    assert_eq!(o["hostname"], "h1");
    assert_eq!(o["os"], "Debian 13");
    assert_eq!(o["kernel"], "6.12");
    assert_eq!(o["arch"], "x86_64");
    assert_eq!(o["agent_version"], "0.2.0");
    assert_eq!(o["proto_version"], proto::PROTO_VERSION);
    assert_eq!(o["draining"], false);
    assert_eq!(o["outdated_agent"], false);
    assert!(o["last_seen_at"].is_string() && o["created_at"].is_string());
    assert_eq!(o["revoked_at"], Value::Null);
    let v6 = server(&list, old);
    assert_eq!(v6["status"], "offline");
    assert_eq!(v6["outdated_agent"], true);
    let d = server(&list, draining);
    assert_eq!(d["status"], "draining");
    assert_eq!(d["draining"], true);
    assert_eq!(d["proto_version"], Value::Null);
    assert_eq!(
        d["outdated_agent"], false,
        "version inconnue : pas de verdict"
    );

    let r = send(
        state,
        &viewer,
        "GET",
        &format!("{SERVERS}?revoked=true"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let list = r.json();
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    let rv = server(&list, revoked);
    assert_eq!(rv["status"], "revoked");
    assert!(rv["revoked_at"].is_string());

    let bad = send(state, &viewer, "GET", &format!("{SERVERS}?x=1"), None).await;
    assert_eq!(bad.status, 422, "{}", bad.raw);

    // Detail : tout serveur, revoque compris ; inconnu ou mal forme : 404.
    let r = send(state, &viewer, "GET", &format!("{SERVERS}/{online}"), None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["name"], "noeud-1");
    let r = send(state, &viewer, "GET", &format!("{SERVERS}/{revoked}"), None).await;
    assert_eq!(r.json()["status"], "revoked");
    for id in [Uuid::new_v4().to_string(), "pas-un-uuid".into()] {
        let r = send(state, &viewer, "GET", &format!("{SERVERS}/{id}"), None).await;
        assert_eq!(r.status, 404, "{}", r.raw);
    }
}

#[tokio::test]
async fn viewer_reads_but_cannot_rename() {
    let inst = instance().await;
    let state = &inst.state;
    let id = insert_server(state, "noeud-1").await;
    let viewer = login(state, "viewer").await;
    let path = format!("{SERVERS}/{id}");
    assert_eq!(send(state, &viewer, "GET", SERVERS, None).await.status, 200);
    assert_eq!(send(state, &viewer, "GET", &path, None).await.status, 200);
    for body in [json!({ "name": "autre" }), json!({ "draining": true })] {
        let r = send(state, &viewer, "PATCH", &path, Some(body)).await;
        assert_eq!(r.status, 403, "{}", r.raw);
    }
    let r = send(
        state,
        &viewer,
        "DELETE",
        &path,
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    let name: String = server_column(state, id, "name").await;
    assert_eq!(name, "noeud-1");
    let drained: Option<String> = server_column(state, id, "draining_at::text").await;
    assert!(drained.is_none());
    let revoked: Option<String> = server_column(state, id, "revoked_at::text").await;
    assert!(revoked.is_none());
}

#[tokio::test]
async fn admin_renames_and_drains_but_cannot_revoke() {
    let inst = instance().await;
    let state = &inst.state;
    let id = insert_server(state, "noeud-1").await;
    let path = format!("{SERVERS}/{id}");
    for role in ["admin", "ops"] {
        let s = login(state, role).await;
        let new_name = format!("noeud-{role}");
        let r = send(state, &s, "PATCH", &path, Some(json!({ "name": new_name }))).await;
        assert_eq!(r.status, 200, "{role} : {}", r.raw);
        assert_eq!(r.json()["name"], new_name.as_str());
        let r = send(state, &s, "PATCH", &path, Some(json!({ "draining": true }))).await;
        assert_eq!(r.status, 200, "{role} : {}", r.raw);
        assert_eq!(r.json()["draining"], true);
        assert_eq!(r.json()["status"], "draining");
        let r = send(
            state,
            &s,
            "PATCH",
            &path,
            Some(json!({ "draining": false })),
        )
        .await;
        assert_eq!(r.json()["draining"], false);
        let r = send(
            state,
            &s,
            "DELETE",
            &path,
            Some(json!({ "password": PASSWORD.as_str() })),
        )
        .await;
        assert_eq!(r.status, 403, "{role} : {}", r.raw);
    }
    let developer = login(state, "developer").await;
    let r = send(
        state,
        &developer,
        "PATCH",
        &path,
        Some(json!({ "draining": true })),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action = 'server.rename'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action = 'server.drain'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action = 'server.undrain'"
        )
        .await,
        2
    );
    let revoked: Option<String> = server_column(state, id, "revoked_at::text").await;
    assert!(revoked.is_none());
    // Corps vide, champ inconnu, revocation par PATCH : 422.
    let admin = login(state, "admin").await;
    for body in [
        json!({}),
        json!({ "name": "x", "revoked": true }),
        json!({ "draining": "oui" }),
    ] {
        let r = send(state, &admin, "PATCH", &path, Some(body.clone())).await;
        assert_eq!(r.status, 422, "{body} : {}", r.raw);
    }
}

#[tokio::test]
async fn owner_needs_step_up_to_revoke() {
    let inst = instance().await;
    let state = &inst.state;
    let id = insert_server(state, "noeud-1").await;
    let path = format!("{SERVERS}/{id}");
    let owner = login(state, "owner").await;
    let r = send(state, &owner, "DELETE", &path, None).await;
    assert_eq!(r.status, 422, "{}", r.raw);
    let r = send(state, &owner, "DELETE", &path, Some(json!({}))).await;
    assert_eq!(r.status, 422, "{}", r.raw);
    let r = send(
        state,
        &owner,
        "DELETE",
        &path,
        Some(json!({ "password": "mauvais mot de passe" })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "invalid_credentials");
    let revoked: Option<String> = server_column(state, id, "revoked_at::text").await;
    assert!(revoked.is_none());
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action = 'server.revoke.failure'"
        )
        .await,
        1
    );
    let r = send(
        state,
        &owner,
        "DELETE",
        &path,
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let revoked: Option<String> = server_column(state, id, "revoked_at::text").await;
    assert!(revoked.is_some());
    // Deja revoque : 409, sans step-up ni nouvel audit.
    let r = send(
        state,
        &owner,
        "DELETE",
        &path,
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "server_revoked");
    // Inconnu : 404.
    let r = send(
        state,
        &owner,
        "DELETE",
        &format!("{SERVERS}/{}", Uuid::new_v4()),
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
}

#[tokio::test]
async fn revoke_disconnects_immediately_and_keeps_the_row() {
    let inst = instance().await;
    let state = &inst.state;
    let id = insert_server(state, "noeud-1").await;
    sqlx::query("UPDATE servers SET hostname = 'h1', address = '198.51.100.20' WHERE id = $1")
        .bind(id)
        .execute(&state.db)
        .await
        .unwrap();
    let sid = shared::ids::ServerId(id);
    let mut rx = state.agents.attach_channel(sid);
    assert!(state.agents.is_connected(sid));
    let owner = login(state, "owner").await;
    let r = send(
        state,
        &owner,
        "DELETE",
        &format!("{SERVERS}/{id}"),
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    // Immediat : sans attendre la relecture periodique des revocations.
    assert!(!state.agents.is_connected(sid));
    assert!(rx.recv().await.is_none(), "file de l'agent fermee");
    // Ligne gardee, avec son historique.
    let (name, hostname, revoked): (String, Option<String>, bool) =
        sqlx::query_as("SELECT name, hostname, revoked_at IS NOT NULL FROM servers WHERE id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(
        (name.as_str(), hostname.as_deref(), revoked),
        ("noeud-1", Some("h1"), true)
    );
    let (actor, detail): (Option<Uuid>, Value) =
        sqlx::query_as("SELECT actor_id, detail FROM audit_events WHERE action = 'server.revoke'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert!(actor.is_some());
    assert_eq!(detail["server_id"], id.to_string());
    assert_eq!(detail["name"], "noeud-1");
    // Plus dans la liste, mais dans celle des revoques ; le nom est libere.
    let list = send(state, &owner, "GET", SERVERS, None).await.json();
    assert!(list.as_array().unwrap().is_empty(), "{list}");
    let list = send(
        state,
        &owner,
        "GET",
        &format!("{SERVERS}?revoked=true"),
        None,
    )
    .await
    .json();
    assert_eq!(server(&list, id)["status"], "revoked");
    let mut conn = state.db.acquire().await.unwrap();
    assert!(!enroll::name_taken(&mut conn, "noeud-1").await.unwrap());
    drop(conn);
    // Un serveur revoque ne se renomme ni ne se draine.
    let admin = login(state, "admin").await;
    for body in [json!({ "name": "autre" }), json!({ "draining": true })] {
        let r = send(
            state,
            &admin,
            "PATCH",
            &format!("{SERVERS}/{id}"),
            Some(body),
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "server_revoked");
    }
}

#[tokio::test]
async fn local_server_cannot_be_revoked() {
    let inst = instance().await;
    let state = &inst.state;
    let local = insert_local(state).await;
    let path = format!("{SERVERS}/{local}");
    let owner = login(state, "owner").await;
    let r = send(
        state,
        &owner,
        "DELETE",
        &path,
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "local_server");
    // Ni renomme ni draine : il porte le nom reserve et sert le panneau.
    for body in [json!({ "name": "panneau" }), json!({ "draining": true })] {
        let r = send(state, &owner, "PATCH", &path, Some(body)).await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "local_server");
    }
    let (name, drained, revoked): (String, bool, bool) = sqlx::query_as(
        "SELECT name, draining_at IS NOT NULL, revoked_at IS NOT NULL FROM servers WHERE id = $1",
    )
    .bind(local)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!((name.as_str(), drained, revoked), ("local", false, false));
    // Ligne de commande : meme refus (fonction partagee).
    let err = admin::revoke_agent(&state.db, shared::ids::ServerId(local))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("local"), "{err}");
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action LIKE 'server.revoke%'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn draining_server_is_not_picked() {
    use control_plane::domain::domains::local_server;
    use control_plane::domain::environments::default_server;
    let inst = instance().await;
    let state = &inst.state;
    // Sans serveur local : le plus ancien serveur non revoque et non draine.
    let first = insert_server(state, "noeud-1").await;
    let second = insert_server(state, "noeud-2").await;
    sqlx::query("UPDATE servers SET created_at = now() + interval '1 second' WHERE id = $1")
        .bind(second)
        .execute(&state.db)
        .await
        .unwrap();
    let mut conn = state.db.acquire().await.unwrap();
    assert_eq!(default_server(&mut conn).await.unwrap(), Some(first));
    assert_eq!(local_server(&mut conn).await.unwrap(), Some(first));
    drop(conn);
    let admin = login(state, "admin").await;
    let r = send(
        state,
        &admin,
        "PATCH",
        &format!("{SERVERS}/{first}"),
        Some(json!({ "draining": true })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let mut conn = state.db.acquire().await.unwrap();
    assert_eq!(default_server(&mut conn).await.unwrap(), Some(second));
    assert_eq!(local_server(&mut conn).await.unwrap(), Some(second));
    // Un environnement place et deploye sur le serveur draine y reste
    // (`server_of` : serveur de placement, v0.2 tranche 2).
    let (project, env) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO projects (id, name, source_kind, image_ref) \
         VALUES ($1, 'p-draine', 'image', 'ghcr.io/acme/app:1')",
    )
    .bind(project)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO environments (id, project_id, name, server_id) \
         VALUES ($1, $2, 'production', $3)",
    )
    .bind(env)
    .bind(project)
    .bind(first)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO deployments (id, project_id, environment_id, server_id, status, trigger, \
         image, created_at, started_at, finished_at) \
         VALUES ($1, $2, $3, $4, 'success', 'manual', 'ghcr.io/acme/app:1', now(), now(), now())",
    )
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(env)
    .bind(first)
    .execute(&mut *conn)
    .await
    .unwrap();
    assert_eq!(
        control_plane::domain::domains::server_of(&mut conn, env)
            .await
            .unwrap(),
        Some(first)
    );
    sqlx::query("UPDATE servers SET draining_at = now() WHERE id = $1")
        .bind(second)
        .execute(&mut *conn)
        .await
        .unwrap();
    assert_eq!(default_server(&mut conn).await.unwrap(), None);
    // Le serveur local passe toujours en premier (il ne se draine pas).
    drop(conn);
    let local = insert_local(state).await;
    let mut conn = state.db.acquire().await.unwrap();
    assert_eq!(default_server(&mut conn).await.unwrap(), Some(local));
    assert_eq!(local_server(&mut conn).await.unwrap(), Some(local));
}

#[tokio::test]
async fn rename_refuses_duplicate_name() {
    let inst = instance().await;
    let state = &inst.state;
    let _a = insert_server(state, "noeud-1").await;
    let b = insert_server(state, "noeud-2").await;
    let gone = insert_server(state, "ancien").await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(gone)
        .execute(&state.db)
        .await
        .unwrap();
    insert_token(state, "en-attente", "").await;
    let admin = login(state, "admin").await;
    let path = format!("{SERVERS}/{b}");
    let rename = |name: &str| json!({ "name": name });
    // Pris par un serveur actif (casse ignoree) ou un jeton en attente.
    for taken in ["noeud-1", "NOEUD-1", "en-attente"] {
        let r = send(state, &admin, "PATCH", &path, Some(rename(taken))).await;
        assert_eq!(r.status, 409, "{taken} : {}", r.raw);
        assert_eq!(r.code(), "name_taken");
    }
    // Invalide ou reserve : 422.
    for bad in ["local", "Local", "", "a b", "-x", &"a".repeat(65)] {
        let r = send(state, &admin, "PATCH", &path, Some(rename(bad))).await;
        assert_eq!(r.status, 422, "{bad:?} : {}", r.raw);
    }
    let name: String = server_column(state, b, "name").await;
    assert_eq!(name, "noeud-2");
    // Nom d'un serveur revoque : libre. Sa propre casse : permis.
    let r = send(state, &admin, "PATCH", &path, Some(rename(" ancien "))).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["name"], "ancien");
    let r = send(state, &admin, "PATCH", &path, Some(rename("Ancien"))).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let detail: Value = sqlx::query_scalar(
        "SELECT detail FROM audit_events WHERE action = 'server.rename' ORDER BY at DESC LIMIT 1",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(detail["server_id"], b.to_string());
    assert_eq!(detail["from"], "ancien");
    assert_eq!(detail["to"], "Ancien");
    // Un jeton ne peut plus prendre le nom.
    let mut conn = state.db.acquire().await.unwrap();
    assert!(enroll::name_taken(&mut conn, "ANCIEN").await.unwrap());
}

/// Agent distant connecte par le vrai lien QUIC + mTLS, revoque par le
/// panneau : connexion fermee aussitot, puis toute reconnexion avec le meme
/// certificat (toujours valide cryptographiquement) est refusee a
/// l'authentification du lien (`UNAUTHORIZED`), avant tout `Hello`.
#[tokio::test]
async fn revoked_agent_cannot_reconnect() {
    use control_plane::agents::transport;
    use proto::{AgentToControl, ControlToAgent, PROTO_VERSION, codec, error_code};
    use quinn::ConnectionError;
    use shared::ids::ServerId;
    const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

    let inst = instance().await;
    let state = &inst.state;
    let ca = pki::Ca::generate("instance").unwrap();
    let mut server_cert = ca.issue_server_cert(&["localhost".into()]).unwrap();
    let tls = transport::LinkTls {
        ca_cert_pem: ca.cert_pem().to_string(),
        cert_pem: server_cert.cert_pem.clone(),
        key_pem: server_cert.key_pem.take().unwrap(),
    };
    let endpoint = transport::bind(
        "127.0.0.1:0".parse().unwrap(),
        transport::server_config(&tls).unwrap(),
    )
    .unwrap();
    let addr = endpoint.local_addr().unwrap();
    tokio::spawn(transport::serve(
        endpoint.clone(),
        state.agents.clone(),
        state.db.clone(),
    ));

    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let cert = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    let identity = ciphera_agent::config::Identity::from_pem(
        cert.cert_pem.as_bytes(),
        key.key_pem().as_bytes(),
        ca.cert_pem().as_bytes(),
    )
    .unwrap();
    let fingerprint = pki::fingerprint_sha256(&pki::der_from_pem(&cert.cert_pem).unwrap());
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, 'noeud-1', 'remote', 'node', $2)",
    )
    .bind(id)
    .bind(&fingerprint)
    .execute(&state.db)
    .await
    .unwrap();
    let client = ciphera_agent::transport::client_config(&identity).unwrap();
    let hello = AgentToControl::Hello {
        version: PROTO_VERSION,
        agent_id: id,
    };

    // Connexion : Hello accepte, agent inscrit.
    let agent = ciphera_agent::transport::client_endpoint(addr).unwrap();
    let conn = tokio::time::timeout(
        WAIT,
        agent
            .connect_with(client.clone(), addr, "localhost")
            .unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    let (mut send_s, mut recv_s) = conn.open_bi().await.unwrap();
    codec::write_frame(&mut send_s, &hello).await.unwrap();
    let reply = tokio::time::timeout(WAIT, codec::read_frame::<_, ControlToAgent>(&mut recv_s))
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(reply, Some(ControlToAgent::Hello { .. })),
        "{reply:?}"
    );
    let deadline = tokio::time::Instant::now() + WAIT;
    while !state.agents.is_connected(id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "agent jamais inscrit"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // En ligne : fin de validite du certificat presente (RFC 3339 avec
    // millisecondes, comme les autres dates), aucune erreur de lien.
    let owner = login(state, "owner").await;
    let (_, not_after) = pki::validity_unix(&pki::der_from_pem(&cert.cert_pem).unwrap()).unwrap();
    let expected = jiff::Timestamp::from_second(not_after)
        .unwrap()
        .strftime("%Y-%m-%dT%H:%M:%S.000Z")
        .to_string();
    state
        .agents
        .set_link_error(id, "erreur d'une connexion precedente".into());
    let r = send(state, &owner, "GET", &format!("{SERVERS}/{id}"), None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let s = r.json();
    assert_eq!(s["online"], true);
    assert_eq!(s["cert_expires_at"], expected.as_str());
    assert_eq!(s["link_error"], Value::Null, "erreur masquee en ligne");
    let created = s["created_at"].as_str().unwrap();
    assert_eq!(created.len(), expected.len(), "{created} / {expected}");

    // Revocation par le panneau : fermee tout de suite (sans relecture
    // periodique des revocations).
    let r = send(
        state,
        &owner,
        "DELETE",
        &format!("{SERVERS}/{id}"),
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert!(!state.agents.is_connected(id));
    tokio::time::timeout(WAIT, conn.closed())
        .await
        .expect("connexion fermee par le plan de controle");

    // Reconnexion avec le meme certificat : refusee.
    let again = ciphera_agent::transport::client_endpoint(addr).unwrap();
    let outcome = async {
        let conn = again
            .connect_with(client, addr, "localhost")
            .ok()?
            .await
            .ok()?;
        let attempt = async {
            let (mut s, mut r) = conn.open_bi().await.ok()?;
            codec::write_frame(&mut s, &hello).await.ok()?;
            codec::read_frame::<_, ControlToAgent>(&mut r).await.ok()?
        };
        let reply = tokio::time::timeout(WAIT, attempt).await.ok().flatten();
        Some((reply, tokio::time::timeout(WAIT, conn.closed()).await.ok()))
    };
    let (reply, closed) = tokio::time::timeout(WAIT * 3, outcome)
        .await
        .expect("delai depasse")
        .expect("poignee de main TLS attendue (refus applicatif)");
    assert!(
        reply.is_none(),
        "Hello repondu a un agent revoque : {reply:?}"
    );
    match closed {
        Some(ConnectionError::ApplicationClosed(close)) => assert_eq!(
            close.error_code,
            quinn::VarInt::from_u32(error_code::UNAUTHORIZED),
            "{close:?}"
        ),
        other => panic!("fermeture UNAUTHORIZED attendue : {other:?}"),
    }
    assert!(!state.agents.is_connected(id));
    endpoint.close(0u32.into(), b"fin du test");
}

/// Hors ligne : la cause du dernier refus du lien est rendue, sans
/// certificat ; une connexion reussie l'efface.
#[tokio::test]
async fn link_error_is_shown_while_offline() {
    let inst = instance().await;
    let state = &inst.state;
    let id = insert_server(state, "noeud-1").await;
    let sid = shared::ids::ServerId(id);
    state
        .agents
        .set_link_error(sid, "Version du protocole incompatible".into());
    let viewer = login(state, "viewer").await;
    let path = format!("{SERVERS}/{id}");
    let s = send(state, &viewer, "GET", &path, None).await.json();
    assert_eq!(s["online"], false);
    assert_eq!(s["link_error"], "Version du protocole incompatible");
    assert_eq!(s["cert_expires_at"], Value::Null);
    let _rx = state.agents.attach_channel(sid);
    let s = send(state, &viewer, "GET", &path, None).await.json();
    assert_eq!(s["online"], true);
    assert_eq!(s["link_error"], Value::Null);
    // Agent sans connexion QUIC : aucun certificat presente.
    assert_eq!(s["cert_expires_at"], Value::Null);
}

/// Revoques : du plus recent au plus ancien ; au-dela de 500, la liste est
/// coupee (les plus anciens) et signalee par `X-Truncated`.
#[tokio::test]
async fn revoked_list_is_newest_first_and_flags_truncation() {
    use control_plane::http::servers::{MAX_SERVERS, TRUNCATED_HEADER};
    let inst = instance().await;
    let state = &inst.state;
    // Revoque il y a 1 s (le plus recent) ... MAX + 1 s (le plus ancien).
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint, revoked_at) \
         SELECT gen_random_uuid(), 'r-' || i, 'remote', 'node', 'fp-' || i, \
                now() - make_interval(secs => i) \
         FROM generate_series(1, $1) AS i",
    )
    .bind(i32::try_from(MAX_SERVERS + 1).unwrap())
    .execute(&state.db)
    .await
    .unwrap();
    let viewer = login(state, "viewer").await;
    let r = send(
        state,
        &viewer,
        "GET",
        &format!("{SERVERS}?revoked=true"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        r.headers.get(TRUNCATED_HEADER).map(|v| v.to_str().unwrap()),
        Some("true")
    );
    let list = r.json();
    let names: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), usize::try_from(MAX_SERVERS).unwrap());
    assert_eq!(&names[..3], ["r-1", "r-2", "r-3"]);
    assert!(!names.contains(&format!("r-{}", MAX_SERVERS + 1).as_str()));
    // Liste active, courte : pas d'en-tete.
    let r = send(state, &viewer, "GET", SERVERS, None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(r.headers.get(TRUNCATED_HEADER).is_none());
}

// --- IP publiques et environnements heberges (v0.2, tranche 2) -------------

/// Changer une IP publique demande la confirmation renforcee (F2 de la revue
/// de la tranche 2) : sans mot de passe 422, mauvais mot de passe 401 compte
/// et audite sans rien changer, refus de fond (adresse, serveur local ou
/// inconnu) avant le mot de passe sans consommer d'essai ; le nom et le
/// drainage seuls restent sans confirmation.
#[tokio::test]
async fn public_ip_change_requires_step_up() {
    let inst = instance().await;
    let state = &inst.state;
    let id = insert_server(state, "noeud-1").await;
    let local = insert_local(state).await;
    let path = format!("{SERVERS}/{id}");
    let admin = login(state, "admin").await;
    let failures = "SELECT count(*) FROM audit_events WHERE action = 'server.public_ip.failure'";
    let attempts = "SELECT count(*) FROM mfa_attempts WHERE NOT succeeded";
    let attempts_before = count(state, attempts).await;

    // Sans preuve : refuse, rien de change.
    let r = send(
        state,
        &admin,
        "PATCH",
        &path,
        Some(json!({ "public_ipv4": "203.0.113.9" })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "password_required");
    let unset: Option<String> = server_column(state, id, "host(public_ipv4)").await;
    assert_eq!(unset, None);

    // Refus de fond avant le mot de passe : aucun essai consomme.
    for (target, body, status, code) in [
        (
            path.clone(),
            json!({ "public_ipv4": "10.0.0.1", "password": "mauvais mot de passe" }),
            422,
            "ip_not_public",
        ),
        (
            format!("{SERVERS}/{local}"),
            json!({ "public_ipv4": "203.0.113.9", "password": "mauvais mot de passe" }),
            409,
            "local_server",
        ),
        (
            format!("{SERVERS}/{}", Uuid::new_v4()),
            json!({ "public_ipv4": "203.0.113.9", "password": "mauvais mot de passe" }),
            404,
            "not_found",
        ),
    ] {
        let r = send(state, &admin, "PATCH", &target, Some(body.clone())).await;
        assert_eq!(r.status, status, "{body} : {}", r.raw);
        assert_eq!(r.code(), code, "{body}");
    }
    assert_eq!(count(state, failures).await, 0);
    assert_eq!(count(state, attempts).await, attempts_before);

    // Mauvais mot de passe : 401, essai compte et echec audite.
    let r = send(
        state,
        &admin,
        "PATCH",
        &path,
        Some(json!({ "public_ipv4": "203.0.113.9", "password": "mauvais mot de passe" })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "invalid_credentials");
    assert_eq!(count(state, failures).await, 1);
    assert_eq!(count(state, attempts).await, attempts_before + 1);
    let unset: Option<String> = server_column(state, id, "host(public_ipv4)").await;
    assert_eq!(unset, None);
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action = 'server.public_ip'"
        )
        .await,
        0
    );

    // Avec la preuve : accepte et audite.
    let r = send(
        state,
        &admin,
        "PATCH",
        &path,
        Some(json!({ "public_ipv4": "203.0.113.9", "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["public_ipv4"], "203.0.113.9");
    assert_eq!(
        count(
            state,
            "SELECT count(*) FROM audit_events WHERE action = 'server.public_ip'"
        )
        .await,
        1
    );

    // Nom et drainage seuls : sans mot de passe.
    let r = send(
        state,
        &admin,
        "PATCH",
        &path,
        Some(json!({ "name": "noeud-2", "draining": true })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["name"], "noeud-2");
}

/// Refus de fond du changement d'IP qui passent avant le mot de passe (revue
/// P13c, M2 et M3) : nom deja pris avec un changement d'IP, serveur revoque.
/// Aucun essai consomme, rien de change.
#[tokio::test]
async fn public_ip_refusals_before_step_up_consume_no_attempt() {
    let inst = instance().await;
    let state = &inst.state;
    let id = insert_server(state, "noeud-1").await;
    insert_server(state, "noeud-2").await;
    let revoked = insert_server(state, "noeud-3").await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(revoked)
        .execute(&state.db)
        .await
        .unwrap();
    let admin = login(state, "admin").await;
    let attempts = "SELECT count(*) FROM mfa_attempts";
    let failures = "SELECT count(*) FROM audit_events WHERE action = 'server.public_ip.failure'";
    let before = count(state, attempts).await;
    for password in ["mauvais mot de passe", PASSWORD.as_str()] {
        let r = send(
            state,
            &admin,
            "PATCH",
            &format!("{SERVERS}/{id}"),
            Some(json!({ "name": "NOEUD-2", "public_ipv4": "203.0.113.9", "password": password })),
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "name_taken");
        let r = send(
            state,
            &admin,
            "PATCH",
            &format!("{SERVERS}/{revoked}"),
            Some(json!({ "public_ipv4": "203.0.113.9", "password": password })),
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "server_revoked");
    }
    assert_eq!(count(state, attempts).await, before);
    assert_eq!(count(state, failures).await, 0);
    let unset: Option<String> = server_column(state, id, "host(public_ipv4)").await;
    assert_eq!(unset, None);
    // Changer la casse de son propre nom reste permis, avec l'IP.
    let r = send(
        state,
        &admin,
        "PATCH",
        &format!("{SERVERS}/{id}"),
        Some(json!({ "name": "Noeud-1", "public_ipv4": "203.0.113.9", "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["name"], "Noeud-1");
}

/// Compte avec TOTP : le changement d'IP exige le code, et un code deja
/// utilise ne resert pas sur cette route (revue P13c, M3).
#[tokio::test]
async fn public_ip_change_needs_the_second_factor() {
    let inst = instance().await;
    let state = &inst.state;
    let id = insert_server(state, "noeud-1").await;
    let path = format!("{SERVERS}/{id}");
    let owner = login(state, "owner").await;
    let (owner, totp) = enrol_totp(state, &owner).await;
    let r = send(
        state,
        &owner,
        "PATCH",
        &path,
        Some(json!({ "public_ipv4": "203.0.113.9", "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "second_factor_required");
    let unset: Option<String> = server_column(state, id, "host(public_ipv4)").await;
    assert_eq!(unset, None);
    away_from_step_boundary().await;
    let code = totp.generate(unix_now()).to_string();
    let r = send(
        state,
        &owner,
        "PATCH",
        &path,
        Some(json!({ "public_ipv4": "203.0.113.9", "password": PASSWORD.as_str(), "code": code })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["public_ipv4"], "203.0.113.9");
    // Code rejoue : refuse, l'IP ne change pas.
    let r = send(
        state,
        &owner,
        "PATCH",
        &path,
        Some(json!({ "public_ipv4": "203.0.113.10", "password": PASSWORD.as_str(), "code": code })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "invalid_code");
    let kept: Option<String> = server_column(state, id, "host(public_ipv4)").await;
    assert_eq!(kept.as_deref(), Some("203.0.113.9"));
}

/// IP publiques d'un serveur distant : `Servers` administration, adresses
/// publiques seulement (precision P02 : 6to4 et Teredo refusees, plages de
/// documentation admises), effacables par `null` ; le serveur local refuse
/// (ses IP viennent de la configuration). Rendues avec le serveur, comme
/// le nombre d'environnements heberges.
#[tokio::test]
async fn public_ip_must_be_public() {
    let inst = instance().await;
    let state = &inst.state;
    let id = insert_server(state, "noeud-1").await;
    let local = insert_local(state).await;
    let path = format!("{SERVERS}/{id}");
    let admin = login(state, "admin").await;
    for (body, code) in [
        (json!({ "public_ipv4": "10.0.0.1" }), "ip_not_public"),
        (json!({ "public_ipv4": "100.64.0.1" }), "ip_not_public"),
        (json!({ "public_ipv4": "127.0.0.1" }), "ip_not_public"),
        (json!({ "public_ipv4": "169.254.0.9" }), "ip_not_public"),
        (json!({ "public_ipv6": "fd00::1" }), "ip_not_public"),
        (json!({ "public_ipv6": "fe80::1" }), "ip_not_public"),
        (
            json!({ "public_ipv6": "2002:cb00:7107::1" }),
            "ip_not_public",
        ),
        (
            json!({ "public_ipv6": "2001:0:4136:e378::1" }),
            "ip_not_public",
        ),
        (
            json!({ "public_ipv6": "::ffff:203.0.113.9" }),
            "ip_not_public",
        ),
        (json!({ "public_ipv6": "2001:2::1" }), "ip_not_public"),
        (json!({ "public_ipv6": "2001:10::1" }), "ip_not_public"),
        (json!({ "public_ipv6": "2001:20::1" }), "ip_not_public"),
        // Famille ou forme : validation.
        (json!({ "public_ipv4": "2a01:4f8::1" }), "validation_failed"),
        (json!({ "public_ipv6": "203.0.113.9" }), "validation_failed"),
        (
            json!({ "public_ipv4": "203.0.113.0/24" }),
            "validation_failed",
        ),
        (json!({ "public_ipv4": 7 }), "validation_failed"),
    ] {
        let r = send(state, &admin, "PATCH", &path, Some(body.clone())).await;
        assert_eq!(r.status, 422, "{body} : {}", r.raw);
        assert_eq!(r.code(), code, "{body}");
    }
    let unset: Option<String> = server_column(state, id, "host(public_ipv4)").await;
    assert_eq!(unset, None);

    let r = send(
        state,
        &admin,
        "PATCH",
        &path,
        Some(json!({
            "public_ipv4": "203.0.113.9",
            "public_ipv6": "2a01:4f8::9",
            "password": PASSWORD.as_str(),
        })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["public_ipv4"], "203.0.113.9");
    assert_eq!(r.json()["public_ipv6"], "2a01:4f8::9");
    assert_eq!(r.json()["environments"], 0);
    let detail: Value = sqlx::query_scalar(
        "SELECT detail FROM audit_events WHERE action = 'server.public_ip' ORDER BY at DESC LIMIT 1",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(detail["server_id"], id.to_string());
    assert_eq!(detail["public_ipv4"], "203.0.113.9");
    // `null` efface ; un champ absent ne change rien.
    let r = send(
        state,
        &admin,
        "PATCH",
        &path,
        Some(json!({ "public_ipv6": null, "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["public_ipv4"], "203.0.113.9");
    assert_eq!(r.json()["public_ipv6"], Value::Null);

    // Developpeur : 403 ; serveur local : 409.
    let developer = login(state, "developer").await;
    let r = send(
        state,
        &developer,
        "PATCH",
        &path,
        Some(json!({ "public_ipv4": "203.0.113.10" })),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    let r = send(
        state,
        &admin,
        "PATCH",
        &format!("{SERVERS}/{local}"),
        Some(json!({ "public_ipv4": "203.0.113.10" })),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "local_server");
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("configuration")
    );
    // Liste : memes champs.
    let list = send(state, &admin, "GET", SERVERS, None).await.json();
    assert_eq!(server(&list, id)["public_ipv4"], "203.0.113.9");
    assert_eq!(server(&list, local)["environments"], 0);
    // Environnements heberges : vide, serveur inconnu 404.
    let r = send(
        state,
        &admin,
        "GET",
        &format!("{SERVERS}/{id}/environments"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json(), json!([]));
    let r = send(
        state,
        &admin,
        "GET",
        &format!("{SERVERS}/{}/environments", Uuid::new_v4()),
        None,
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
}
