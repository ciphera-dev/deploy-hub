//! Jetons de jonction des serveurs distants (`/api/servers/join-tokens…`) :
//! proprietaire seulement, confirmation renforcee, jeton montre une fois et
//! stocke hache, refus explicites (lien en boucle locale, IP publique
//! inconnue, famille d'adresse, nom, nombre de jetons), purge et etat.

mod common;

use std::net::IpAddr;
use std::sync::Arc;

use common::TempDir;
use common::api::{Reply, Req, call};
use control_plane::agents::enroll::{
    self, JOIN_TOKEN_PREFIX, MAX_PENDING_JOIN_TOKENS, join_string, parse_join_string,
};
use control_plane::auth::password;
use control_plane::state::AppState;
use rcgen::PublicKeyData;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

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
    let inst = instance().await;
    let state = &inst.state;
    let owner = login(state, "owner").await;
    let r = create(state, &owner, "web-1").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.cache_control.as_deref(), Some("no-store"));
    let body = r.json();
    let join = body["join"].as_str().unwrap();
    let command = body["command"].as_str().unwrap();
    assert_eq!(
        command,
        format!("curl -fsSL https://get.ciphera.ch/install.sh | sudo sh -s -- --join {join}")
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
    for table in ["join_tokens", "audit_events"] {
        let found: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} t WHERE strpos(t::text, $1) > 0 OR strpos(t::text, $2) > 0"
        )))
        .bind(&token)
        .bind(&token[JOIN_TOKEN_PREFIX.len()..])
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert_eq!(found, 0, "jeton en clair dans {table}");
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
    reconfigure(&mut inst.state, "0.0.0.0", None);
    let owner = login(&inst.state, "owner").await;
    let r = create(&inst.state, &owner, "web-1").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "public_ip_unknown");
    assert_eq!(
        count(&inst.state, "SELECT count(*) FROM join_tokens").await,
        0
    );
}

#[tokio::test]
async fn link_must_listen_on_the_public_ip_family() {
    let mut inst = instance().await;
    let owner = login(&inst.state, "owner").await;
    // IPv6 seule pour une IP publique IPv4, et l'inverse : refus.
    for (bind, ip) in [
        ("2001:db8::1", PUBLIC_IP),
        ("0.0.0.0", "2001:db8::7"),
        ("198.51.100.2", "2001:db8::7"),
    ] {
        reconfigure(&mut inst.state, bind, Some(ip));
        let r = create(&inst.state, &owner, "web-1").await;
        assert_eq!(r.status, 409, "{bind} / {ip} : {}", r.raw);
        assert_eq!(r.code(), "link_family_mismatch", "{bind} / {ip}");
    }
    assert_eq!(
        count(&inst.state, "SELECT count(*) FROM join_tokens").await,
        0
    );
    // `::` couvre les deux familles (double pile), adresse precise de la
    // meme famille (derriere un NAT : IP privee) : acceptes.
    for (n, (bind, ip)) in [
        ("::", PUBLIC_IP),
        ("::", "2001:db8::7"),
        ("198.51.100.2", PUBLIC_IP),
        ("2001:db8::1", "2001:db8::7"),
    ]
    .into_iter()
    .enumerate()
    {
        reconfigure(&mut inst.state, bind, Some(ip));
        let r = create(&inst.state, &owner, &format!("web-{n}")).await;
        assert_eq!(r.status, 201, "{bind} / {ip} : {}", r.raw);
        let (url, _, _) = parse_join_string(r.json()["join"].as_str().unwrap()).unwrap();
        let shown: IpAddr = ip.parse().unwrap();
        assert_eq!(
            url,
            format!("https://{}", std::net::SocketAddr::new(shown, 8443))
        );
    }
}

#[tokio::test]
async fn server_names_are_checked() {
    let inst = instance().await;
    let state = &inst.state;
    let owner = login(state, "owner").await;
    // Forme et nom reserve : 422.
    let long = "x".repeat(65);
    for bad in [
        "", "   ", "local", "LOCAL", "Local", "web 1", "web/1", "é", "a\nb", &long,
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
    // Expire depuis 1 h, certificat emis : garde, certificat vide.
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
            .bind(vec![old, recent, live])
            .fetch_all(&state.db)
            .await
            .unwrap();
    assert!(rows.iter().all(|(id, _)| *id != old), "jeton ancien garde");
    let get = |id| rows.iter().find(|(i, _)| *i == id).map(|(_, c)| c.clone());
    assert_eq!(get(recent), Some(None));
    assert_eq!(get(live), Some(Some(cert.to_string())));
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
