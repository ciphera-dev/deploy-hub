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
use control_plane::auth::password;
use control_plane::cli::admin;
use control_plane::domain::domains::panel::Panel;
use control_plane::state::AppState;
use rcgen::PublicKeyData;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const CURL: &str = "curl --proto '=https' --tlsv1.2 -fsSL";

const PASSWORD: &str = "correct horse battery staple";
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
    .bind(password::hash(PASSWORD).unwrap())
    .bind(role)
    .execute(&state.db)
    .await
    .unwrap();
    let r = call(
        state,
        "POST",
        "/api/auth/login",
        Req {
            body: Some(json!({ "email": email, "password": PASSWORD })),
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
        Some(json!({ "name": name, "password": PASSWORD })),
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
    assert_eq!(
        command,
        format!("{CURL} https://get.ciphera.ch/install.sh | sudo sh -s -- --join {join}")
    );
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
        Some(json!({ "name": "web-1", "password": PASSWORD, "code": "abcd-efgh" })),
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
        Some(json!({ "name": "web-1", "password": PASSWORD, "code": code })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    // Code consomme : il ne resert pas.
    let r = send(
        state,
        &owner,
        "POST",
        URL,
        Some(json!({ "name": "web-2", "password": PASSWORD, "code": code })),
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
        Some(json!({ "current_password": PASSWORD })),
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
