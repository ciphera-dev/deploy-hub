//! Version de l'instance et demande de mise a jour (`/api/system/*`).
//! La verification de la derniere version est testee contre un serveur
//! simule local (wiremock) : jamais le vrai reseau. `latest.json` y est
//! signe par une cle jetable, donnee au plan de controle a la place des
//! cles integrees.

mod common;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use common::TempDir;
use common::api::{DIRECT, Reply, Req, call};
use control_plane::auth::password;
use control_plane::http::update::LatestRelease;
use control_plane::state::AppState;
use serde_json::{Value, json};
use shared::config::Config;
use shared::update::{KEY_FILE, REQUEST_FILE, UpdateRequest, load_key};
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PASSWORD: &str = "correct horse battery staple";

type Session = (String, String);

async fn login(state: &AppState, role: &str) -> Session {
    let id = Uuid::new_v4();
    let email = format!("{role}-{}@example.com", id.simple());
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) VALUES ($1, $2, $3, $4, 'Test', now())",
    )
    .bind(id)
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
            peer: Some(DIRECT),
            body,
            ..Req::default()
        },
    )
    .await
}

fn with_check(state: &mut AppState, enabled: bool, base: &str) {
    state.cfg = Arc::new(Config {
        update_check: enabled,
        release_base_url: base.to_string(),
        ..(*state.cfg).clone()
    });
}

fn current() -> String {
    format!("v{}", env!("CARGO_PKG_VERSION"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Cle jetable qui signe les `latest.json` de test.
struct Signer(minisign::KeyPair);

impl Signer {
    fn new() -> Self {
        Signer(minisign::KeyPair::generate_unencrypted_keypair().unwrap())
    }

    /// Le plan de controle ne fait confiance qu'a cette cle.
    fn trust(&self, state: &mut AppState) {
        state.releases = LatestRelease::with_pubkeys(vec![self.0.pk.to_base64()]);
    }

    fn sign(&self, data: &str, comment: &str) -> String {
        minisign::sign(
            Some(&self.0.pk),
            &self.0.sk,
            data.as_bytes(),
            Some(comment),
            None,
        )
        .unwrap()
        .to_string()
    }
}

/// Commentaire de confiance de `latest.json` (install/sign-latest.sh).
fn comment(version: &str, issued: u64) -> String {
    let expires = issued + shared::latest::VALIDITY_SECS;
    format!("ciphera-latest version={version} issued={issued} expires={expires}")
}

/// Sert `latest.json` (`json`) et sa signature `sig`.
async fn serve_latest(server: &MockServer, json: &str, sig: &str, expect: u64) {
    Mock::given(method("GET"))
        .and(path("/releases/latest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(json))
        .expect(expect)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/releases/latest.json.minisig"))
        .respond_with(ResponseTemplate::new(200).set_body_string(sig))
        .expect(expect)
        .mount(server)
        .await;
}

/// `GET /api/system/version` d'un panneau qui lit `server` et ne fait
/// confiance qu'a `signer`.
async fn version_seen(server: &MockServer, signer: &Signer) -> Value {
    let (mut state, _db) = common::state().await;
    with_check(&mut state, true, &server.uri());
    signer.trust(&mut state);
    let admin = login(&state, "admin").await;
    let r = send(&state, &admin, "GET", "/api/system/version", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    r.json()
}

/// Instance configuree (ligne `instance`, reglage du panneau par defaut).
async fn instance(state: &AppState) {
    sqlx::query(
        "INSERT INTO instance (id, name, slug, timezone, language) \
         VALUES ($1, 'Acme', 'acme', 'Europe/Zurich', 'fr')",
    )
    .bind(Uuid::new_v4())
    .execute(&state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn version_check_is_on_by_default() {
    let (state, _db) = common::state().await;
    assert!(state.cfg.update_check, "activee par defaut");
    instance(&state).await;
    let stored: bool = sqlx::query_scalar("SELECT update_check FROM instance")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert!(stored, "reglage du panneau active par defaut");
    let admin = login(&state, "admin").await;
    let r = send(&state, &admin, "GET", "/api/settings/general", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["update_check"], true);
    assert_eq!(r.json()["update_check_env_off"], false);
}

/// `CIPHERA_UPDATE_CHECK=0` : prioritaire sur le reglage du panneau, rien
/// n'est contacte, meme reglage rallume.
#[tokio::test]
async fn version_check_cut_by_env_contacts_nothing() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let (mut state, _db) = common::state().await;
    with_check(&mut state, false, &server.uri());
    instance(&state).await;
    let admin = login(&state, "admin").await;

    let r = send(&state, &admin, "GET", "/api/system/version", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        r.json(),
        json!({ "current": current(), "update_check_off": true })
    );
    let r = send(&state, &admin, "GET", "/api/settings/general", None).await;
    assert_eq!(r.json()["update_check_env_off"], true);
    let r = send(
        &state,
        &admin,
        "PATCH",
        "/api/settings/general",
        Some(json!({ "update_check": true })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let r = send(&state, &admin, "GET", "/api/system/version", None).await;
    assert_eq!(
        r.json(),
        json!({ "current": current(), "update_check_off": true })
    );
    server.verify().await;

    let viewer = login(&state, "viewer").await;
    let r = send(&state, &viewer, "GET", "/api/system/version", None).await;
    assert_eq!(r.status, 403);
}

#[tokio::test]
async fn version_check_opt_in_reads_latest_once() {
    let server = MockServer::start().await;
    let signer = Signer::new();
    let json = json!({
        "version": "v9.9.9",
        "changelog_url": "https://get.ciphera.ch/releases/v9.9.9/CHANGELOG.md"
    })
    .to_string();
    let sig = signer.sign(&json, &comment("v9.9.9", now() - 3600));
    serve_latest(&server, &json, &sig, 1).await;
    let (mut state, _db) = common::state().await;
    with_check(&mut state, true, &server.uri());
    signer.trust(&mut state);
    let admin = login(&state, "admin").await;

    for _ in 0..2 {
        let r = send(&state, &admin, "GET", "/api/system/version", None).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        assert_eq!(
            r.json(),
            json!({
                "current": current(),
                "latest": "v9.9.9",
                "changelog_url": "https://get.ciphera.ch/releases/v9.9.9/CHANGELOG.md"
            })
        );
    }
    server.verify().await;
    // Aucune donnee de l'instance : ni requete, ni version dans l'agent.
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 2);
    for r in &received {
        assert_eq!(r.url.query(), None);
        assert_eq!(r.headers["user-agent"], "ciphera");
        assert!(r.headers.get("cookie").is_none());
    }
}

/// Interrupteur de Parametres › General : administrateur, CSRF, audit ;
/// coupe, plus aucune requete ni cache utilise ; rallume, nouvelle lecture.
#[tokio::test]
async fn panel_toggle_cuts_the_check_and_its_cache() {
    let server = MockServer::start().await;
    let signer = Signer::new();
    let json = json!({ "version": "v9.9.9" }).to_string();
    let sig = signer.sign(&json, &comment("v9.9.9", now() - 3600));
    serve_latest(&server, &json, &sig, 2).await;
    let (mut state, _db) = common::state().await;
    with_check(&mut state, true, &server.uri());
    signer.trust(&mut state);
    instance(&state).await;
    let admin = login(&state, "admin").await;
    let developer = login(&state, "developer").await;
    let toggle = |on: bool| Some(json!({ "update_check": on }));

    let r = send(&state, &admin, "GET", "/api/system/version", None).await;
    assert_eq!(r.json()["latest"], "v9.9.9");

    // Sans jeton CSRF ou sans droit : refuse, rien ne change.
    let r = call(
        &state,
        "PATCH",
        "/api/settings/general",
        Req {
            cookie: Some(&admin.0),
            peer: Some(DIRECT),
            body: toggle(false),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    let r = send(
        &state,
        &developer,
        "PATCH",
        "/api/settings/general",
        toggle(false),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);

    let r = send(
        &state,
        &admin,
        "PATCH",
        "/api/settings/general",
        toggle(false),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["update_check"], false);
    let detail: Value = sqlx::query_scalar(
        "SELECT detail FROM audit_events WHERE action = 'settings.general.update'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(detail["update_check"], false, "{detail}");
    assert_eq!(detail["fields"], json!(["update_check"]), "{detail}");

    // Coupee : la version en cache n'est plus rendue.
    let r = send(&state, &admin, "GET", "/api/system/version", None).await;
    assert_eq!(
        r.json(),
        json!({ "current": current(), "update_check_off": true })
    );

    // Rallumee : relue (cache vide a la coupure).
    let r = send(
        &state,
        &admin,
        "PATCH",
        "/api/settings/general",
        toggle(true),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let r = send(&state, &admin, "GET", "/api/system/version", None).await;
    assert_eq!(r.json()["latest"], "v9.9.9");
    server.verify().await;
}

#[tokio::test]
async fn bad_latest_answer_is_ignored() {
    let signer = Signer::new();
    let server = MockServer::start().await;
    let json = json!({ "version": "v1.0.0", "changelog_url": "javascript:alert(1)" }).to_string();
    serve_latest(
        &server,
        &json,
        &signer.sign(&json, &comment("v1.0.0", now())),
        1,
    )
    .await;
    assert_eq!(
        version_seen(&server, &signer).await,
        json!({ "current": current(), "latest": "v1.0.0" }),
        "lien non https retire"
    );

    // Version mal formee, meme signee.
    let server = MockServer::start().await;
    let json = "{\"version\":\"latest\"}";
    serve_latest(
        &server,
        json,
        &signer.sign(json, &comment("v1.0.0", now())),
        1,
    )
    .await;
    assert_eq!(
        version_seen(&server, &signer).await,
        json!({ "current": current() })
    );
}

#[tokio::test]
async fn latest_signature_required() {
    let signer = Signer::new();
    let json = "{\"version\":\"v9.9.9\"}";
    let good = signer.sign(json, &comment("v9.9.9", now() - 3600));

    // Sans signature (404) : ignore.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/releases/latest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(json))
        .mount(&server)
        .await;
    assert_eq!(
        version_seen(&server, &signer).await,
        json!({ "current": current() })
    );

    // Signe par une autre cle.
    let server = MockServer::start().await;
    let other = Signer::new().sign(json, &comment("v9.9.9", now() - 3600));
    serve_latest(&server, json, &other, 1).await;
    assert_eq!(
        version_seen(&server, &signer).await,
        json!({ "current": current() })
    );

    // Version annoncee modifiee apres la signature.
    let server = MockServer::start().await;
    serve_latest(&server, "{\"version\":\"v9.9.8\"}", &good, 1).await;
    assert_eq!(
        version_seen(&server, &signer).await,
        json!({ "current": current() })
    );

    // Commentaire de confiance par defaut (ni version ni echeance).
    let server = MockServer::start().await;
    let plain = signer.sign(json, "timestamp:1800000000\tfile:latest.json");
    serve_latest(&server, json, &plain, 1).await;
    assert_eq!(
        version_seen(&server, &signer).await,
        json!({ "current": current() })
    );

    // Date de signature a plus d'un jour dans le futur : refusee.
    let server = MockServer::start().await;
    let future = signer.sign(json, &comment("v9.9.9", now() + 2 * 24 * 3600));
    serve_latest(&server, json, &future, 1).await;
    assert_eq!(
        version_seen(&server, &signer).await,
        json!({ "current": current() })
    );

    // Cles integrees (production) : la cle jetable n'est pas acceptee.
    let server = MockServer::start().await;
    serve_latest(&server, json, &good, 1).await;
    let (mut state, _db) = common::state().await;
    with_check(&mut state, true, &server.uri());
    let admin = login(&state, "admin").await;
    let r = send(&state, &admin, "GET", "/api/system/version", None).await;
    assert_eq!(r.json(), json!({ "current": current() }));
}

#[tokio::test]
async fn latest_version_mismatch_refused() {
    let signer = Signer::new();
    let server = MockServer::start().await;
    // Signature valide, mais le commentaire signe annonce une autre version.
    let json = "{\"version\":\"v9.9.9\"}";
    serve_latest(
        &server,
        json,
        &signer.sign(json, &comment("v9.9.8", now())),
        1,
    )
    .await;
    assert_eq!(
        version_seen(&server, &signer).await,
        json!({ "current": current() })
    );
}

#[tokio::test]
async fn expired_latest_warns_not_blocks() {
    let signer = Signer::new();
    let server = MockServer::start().await;
    // Signe il y a 200 jours : echeance (120 jours) depassee.
    let json = "{\"version\":\"v9.9.9\"}";
    let sig = signer.sign(json, &comment("v9.9.9", now() - 200 * 24 * 3600));
    serve_latest(&server, json, &sig, 1).await;
    assert_eq!(
        version_seen(&server, &signer).await,
        json!({ "current": current(), "latest": "v9.9.9", "latest_expired": true })
    );
}

#[tokio::test]
async fn update_request_is_owner_only_reauthenticated_and_signed() {
    let tmp = TempDir::new();
    let config = TempDir::new();
    let (mut state, _db) = common::state_in(&config.0, &tmp.0).await;
    // Dossier surveille par l'unite .path = dossier de donnees des tests.
    state.update_request_dir = tmp.0.clone();
    // Cle des demandes posee par `ciphera init` (ou l'updater).
    let key_path = config.0.join(KEY_FILE);
    let (key, created) = shared::update::ensure_key(&key_path, None).unwrap();
    assert!(created);
    let file = tmp.0.join(REQUEST_FILE);
    let body = |version: &str, pw: &str| Some(json!({ "version": version, "password": pw }));

    // Administrateur non proprietaire : 403.
    let admin = login(&state, "admin").await;
    let r = send(
        &state,
        &admin,
        "POST",
        "/api/system/update",
        body("v99.0.0", PASSWORD),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);

    let owner = login(&state, "owner").await;
    // Sans jeton CSRF : 403.
    let r = call(
        &state,
        "POST",
        "/api/system/update",
        Req {
            cookie: Some(&owner.0),
            body: body("v99.0.0", PASSWORD),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 403);
    // Mot de passe faux : 401.
    let r = send(
        &state,
        &owner,
        "POST",
        "/api/system/update",
        body("v99.0.0", "faux"),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    // Version mal formee, egale ou inferieure : 422.
    let r = send(
        &state,
        &owner,
        "POST",
        "/api/system/update",
        body("latest", PASSWORD),
    )
    .await;
    assert_eq!(r.status, 422);
    for v in [current(), "v0.0.1".to_string()] {
        let r = send(
            &state,
            &owner,
            "POST",
            "/api/system/update",
            body(&v, PASSWORD),
        )
        .await;
        assert_eq!(r.status, 422, "{v} : {}", r.raw);
        assert_eq!(r.code(), "not_newer");
    }
    assert!(!file.exists(), "aucune demande deposee");

    let r = send(
        &state,
        &owner,
        "POST",
        "/api/system/update",
        body("v99.0.0", PASSWORD),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(r.json()["version"], "v99.0.0");
    // Le panneau previent : en cas d'echec, retour arriere avec la base
    // sauvegardee juste avant, ecritures faites pendant la mise a jour perdues.
    let notice = r.json()["notice"].as_str().unwrap().to_string();
    assert!(
        notice.contains("60 s") && notice.contains("perdues"),
        "{notice}"
    );

    // Demande signee avec update-hmac.key (jamais l'identite age), ecrite
    // sans fichier temporaire restant.
    let req = UpdateRequest::from_json(&std::fs::read(&file).unwrap()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(req.verify(&key[..], now).unwrap().to_string(), "v99.0.0");
    let leftovers: Vec<_> = std::fs::read_dir(&tmp.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != REQUEST_FILE)
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Audit de la demande, sans mot de passe.
    let detail: Value = sqlx::query_scalar(
        "SELECT detail FROM audit_events WHERE action = 'system.update.request'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(detail["to"], "v99.0.0");
    assert!(!detail.to_string().contains(PASSWORD));
    // Date signee dans la demande, journalisee telle quelle (rapprochement
    // de l'avancement par egalite).
    let req = UpdateRequest::from_json(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(detail["requested_at"], req.requested_at);
}

/// Le plan de controle et `ciphera-updater.path` partagent le dossier de la
/// demande (`/var/lib/ciphera`) : avec un autre dossier de donnees, la
/// demande ne serait jamais lue, donc refus explicite.
#[tokio::test]
async fn update_request_refused_when_the_data_dir_is_not_watched() {
    let tmp = TempDir::new();
    let (state, _db) = common::state_in(&tmp.0, &tmp.0).await;
    assert_eq!(
        state.update_request_dir,
        std::path::PathBuf::from(shared::update::REQUEST_DIR)
    );
    let owner = login(&state, "owner").await;
    let r = send(
        &state,
        &owner,
        "POST",
        "/api/system/update",
        Some(json!({ "version": "v99.0.0", "password": PASSWORD })),
    )
    .await;
    assert_eq!(r.status, 503, "{}", r.raw);
    assert_eq!(r.code(), "updates_unavailable");
    assert!(
        r.raw
            .contains("mises à jour indisponibles avec ce répertoire de données"),
        "{}",
        r.raw
    );
    assert!(!tmp.0.join(REQUEST_FILE).exists());
}

/// Cle des demandes absente (installation anterieure, avant que l'updater ne
/// la cree) : 503 explicite, sans re-authentification ni demande deposee.
#[tokio::test]
async fn update_request_without_hmac_key_is_unavailable() {
    let tmp = TempDir::new();
    let config = TempDir::new();
    let (mut state, _db) = common::state_in(&config.0, &tmp.0).await;
    state.update_request_dir = tmp.0.clone();
    let owner = login(&state, "owner").await;
    let attempts = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mfa_attempts")
            .fetch_one(&state.db)
            .await
            .unwrap()
    };
    let failures = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_events WHERE action = 'system.update.failure'",
        )
        .fetch_one(&state.db)
        .await
        .unwrap()
    };
    let before = attempts().await;
    // Mot de passe faux : la cle manque d'abord, aucun essai consomme.
    let r = send(
        &state,
        &owner,
        "POST",
        "/api/system/update",
        Some(json!({ "version": "v99.0.0", "password": "faux" })),
    )
    .await;
    assert_eq!(r.status, 503, "{}", r.raw);
    assert_eq!(r.code(), "updates_unavailable");
    assert!(r.raw.contains("update-hmac.key"), "{}", r.raw);
    assert!(!tmp.0.join(REQUEST_FILE).exists());
    assert_eq!(attempts().await, before, "aucun essai MFA consomme");
    assert_eq!(failures().await, 0, "aucun echec audite");

    // Reste d'une creation interrompue (0 octet) : meme 503, pas de 500.
    std::fs::write(config.0.join(KEY_FILE), b"").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            config.0.join(KEY_FILE),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let r = send(
        &state,
        &owner,
        "POST",
        "/api/system/update",
        Some(json!({ "version": "v99.0.0", "password": "faux" })),
    )
    .await;
    assert_eq!(r.status, 503, "{}", r.raw);
    assert_eq!(r.code(), "updates_unavailable");
    assert!(r.raw.contains("invalide"), "{}", r.raw);
    assert_eq!(attempts().await, before);
    assert_eq!(failures().await, 0);
    std::fs::remove_file(config.0.join(KEY_FILE)).unwrap();

    // Cle posee : la demande passe, signee avec elle.
    let (key, _) = shared::update::ensure_key(&config.0.join(KEY_FILE), None).unwrap();
    let r = send(
        &state,
        &owner,
        "POST",
        "/api/system/update",
        Some(json!({ "version": "v99.0.0", "password": PASSWORD })),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let req = UpdateRequest::from_json(&std::fs::read(tmp.0.join(REQUEST_FILE)).unwrap()).unwrap();
    assert_eq!(*load_key(&config.0.join(KEY_FILE)).unwrap(), *key);
    assert!(req.verify(&key[..], req.requested_at).is_ok());
}

/// Demande journalisee (`system.update.request`) vers `to`, signee a
/// `requested_at` (`None` : ligne d'avant `requested_at`).
async fn requested(state: &AppState, to: &str, requested_at: Option<u64>) {
    let mut detail = json!({ "ip": "127.0.0.1", "from": "v0.1.0", "to": to });
    if let Some(at) = requested_at {
        detail["requested_at"] = json!(at);
    }
    sqlx::query(
        "INSERT INTO audit_events (id, action, detail) VALUES ($1, 'system.update.request', $2)",
    )
    .bind(Uuid::new_v4())
    .bind(detail)
    .execute(&state.db)
    .await
    .unwrap();
}

async fn forget_requests(state: &AppState) {
    sqlx::query("DELETE FROM audit_events WHERE action = 'system.update.request'")
        .execute(&state.db)
        .await
        .unwrap();
}

/// Avancement ecrit par l'updater : donnee non fiable, rapprochee de la
/// derniere demande par sa version et sa date signee (egalite). Fichier
/// corrompu, trop long, perime, d'une autre version ou d'une autre demande :
/// ignore.
#[tokio::test]
async fn update_status_is_read_only_when_it_matches_the_last_request() {
    use shared::update::status::{STATUS_FILE, UpdateState, UpdateStatus, write_status};
    let tmp = TempDir::new();
    let config = TempDir::new();
    let (mut state, _db) = common::state_in(&config.0, &tmp.0).await;
    state.update_request_dir = tmp.0.clone();
    with_check(&mut state, false, "https://releases.invalid");
    let admin = login(&state, "admin").await;
    let file = tmp.0.join(STATUS_FILE);
    let req = now() - 60;
    let status = |state: UpdateState, at: u64, detail: &str| UpdateStatus {
        version: "v0.2.0".into(),
        from: "v0.1.0".into(),
        requested_at: req,
        state,
        at,
        detail: detail.into(),
    };
    let seen = |state: &AppState| {
        let state = state.clone();
        let admin = admin.clone();
        async move {
            let r = send(&state, &admin, "GET", "/api/system/update-status", None).await;
            assert_eq!(r.status, 200, "{}", r.raw);
            let v = send(&state, &admin, "GET", "/api/system/version", None).await;
            assert_eq!(
                v.json().get("update_status"),
                r.json().get("update_status"),
                "meme avancement dans /api/system/version"
            );
            r.json()
        }
    };

    // Sans demande journalisee : rien, meme avec un fichier.
    write_status(&file, &status(UpdateState::Installing, now(), ""), None).unwrap();
    assert_eq!(seen(&state).await, json!({}));

    requested(&state, "v0.2.0", Some(req)).await;
    let at = now();
    write_status(&file, &status(UpdateState::Installing, at, ""), None).unwrap();
    assert_eq!(
        seen(&state).await,
        json!({ "update_status": {
            "version": "v0.2.0", "from": "v0.1.0", "requested_at": req,
            "state": "installing", "at": at
        }})
    );

    // Retour arriere en echec : etat final propre, rendu tel quel.
    write_status(
        &file,
        &status(UpdateState::Failed, now(), "Intervention nécessaire."),
        None,
    )
    .unwrap();
    assert_eq!(seen(&state).await["update_status"]["state"], "failed");

    // Echec : cause nettoyee (controle, invisibles) rendue en texte.
    let raw = format!(
        r#"{{"version":"v0.2.0","from":"v0.1.0","requested_at":{req},"state":"rolled_back","at":{},"detail":"panneau muet\u0007 apres\u202e le redemarrage"}}"#,
        now()
    );
    std::fs::write(&file, raw).unwrap();
    let s = seen(&state).await;
    assert_eq!(s["update_status"]["state"], "rolled_back");
    assert_eq!(
        s["update_status"]["detail"],
        "panneau muet apres le redemarrage"
    );

    // Corrompu, champ inconnu, trop long : ignore.
    for bad in [
        "{pas du json".to_string(),
        format!(
            r#"{{"version":"v0.2.0","from":"v0.1.0","requested_at":{req},"state":"done","at":{},"x":1}}"#,
            now()
        ),
        format!(
            r#"{{"version":"v0.2.0","from":"v0.1.0","requested_at":{req},"state":"done","at":{},"detail":"{}"}}"#,
            now(),
            "a".repeat(4096)
        ),
    ] {
        std::fs::write(&file, bad).unwrap();
        assert_eq!(seen(&state).await, json!({}));
    }

    // Autre version que la demande : ignore.
    let other = UpdateStatus {
        version: "v0.3.0".into(),
        ..status(UpdateState::Done, now(), "")
    };
    write_status(&file, &other, None).unwrap();
    assert_eq!(seen(&state).await, json!({}));

    // Issue d'une demande precedente (quelques secondes plus tot) : ignoree,
    // une nouvelle demande ne reprend jamais l'issue de l'ancienne.
    let previous = UpdateStatus {
        requested_at: req - 30,
        ..status(UpdateState::Refused, now(), "")
    };
    write_status(&file, &previous, None).unwrap();
    assert_eq!(seen(&state).await, json!({}));

    // Demande journalisee sans date signee (avant ce changement) : ignore.
    forget_requests(&state).await;
    requested(&state, "v0.2.0", None).await;
    write_status(&file, &status(UpdateState::Done, now(), ""), None).unwrap();
    assert_eq!(seen(&state).await, json!({}));

    // Etape perimee : plus rien depuis plus de 35 min.
    forget_requests(&state).await;
    requested(&state, "v0.2.0", Some(req)).await;
    write_status(
        &file,
        &status(UpdateState::BackingUp, now() - 36 * 60, ""),
        None,
    )
    .unwrap();
    assert_eq!(seen(&state).await, json!({}));

    // Lecteur : 403, comme /api/system/version.
    let viewer = login(&state, "viewer").await;
    let r = send(&state, &viewer, "GET", "/api/system/update-status", None).await;
    assert_eq!(r.status, 403);
}
