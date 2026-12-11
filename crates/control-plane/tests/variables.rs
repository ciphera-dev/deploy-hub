//! Variables d'environnement : projet et globales, secrets chiffres (age)
//! en ecriture seule, mode `.env`, export sans secrets, priorite du projet,
//! injection dans `DeploySpec.env` a l'envoi et masquage des journaux.

mod common;

use common::api::{Reply, Req, call};
use control_plane::auth::password;
use control_plane::domain::deployments::{orchestrator, retention};
use control_plane::domain::logs::hub::Source;
use control_plane::domain::logs::redact::MASK;
use control_plane::jobs::{self, JobKind};
use control_plane::state::AppState;
use proto::{
    AgentToControl, ControlToAgent, DeploySpec, LogLine, LogStream, LogTarget, Stage, StageStatus,
};
use serde_json::{Value, json};
use shared::ids::{DeploymentId, ServerId};
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;

const PASSWORD: &str = "correct horse battery staple";
const SECRET: &str = "sk_test_NeverReturnedValue42";
const OTHER_SECRET: &str = "postgres://web:An0therS3cret@db:5432/app";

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

async fn image_project(state: &AppState, name: &str) -> Uuid {
    let dev = login(state, "developer").await;
    let r = send(
        state,
        &dev,
        "POST",
        "/api/projects",
        Some(json!({ "name": name, "source": { "type": "image", "image": "ghcr.io/acme/app:1" } })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap()
}

async fn put_var(state: &AppState, s: &Session, project: Uuid, body: Value) -> Reply {
    send(
        state,
        s,
        "PUT",
        &format!("/api/projects/{project}/variables?env=production"),
        Some(body),
    )
    .await
}

async fn list(state: &AppState, s: &Session, project: Uuid) -> Vec<Value> {
    let r = send(
        state,
        s,
        "GET",
        &format!("/api/projects/{project}/variables?env=production"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(!r.raw.contains(SECRET) && !r.raw.contains(OTHER_SECRET));
    r.json().as_array().unwrap().clone()
}

fn row<'a>(rows: &'a [Value], key: &str) -> &'a Value {
    rows.iter()
        .find(|r| r["key"] == key)
        .unwrap_or_else(|| panic!("{key} absent de {rows:?}"))
}

async fn create_global(state: &AppState, s: &Session, body: Value) -> Value {
    let r = send(state, s, "POST", "/api/variables", Some(body)).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert!(!r.raw.contains(SECRET) && !r.raw.contains(OTHER_SECRET));
    r.json()
}

async fn sealed(state: &AppState, project: Uuid, key: &str) -> (Option<String>, Option<Vec<u8>>) {
    sqlx::query_as(
        "SELECT v.value, v.value_sealed FROM project_variables v \
         JOIN environments e ON e.id = v.environment_id \
         WHERE e.project_id = $1 AND v.key = $2",
    )
    .bind(project)
    .bind(key)
    .fetch_one(&state.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn secret_value_never_returned() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    let admin = login(&state, "admin").await;

    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "STRIPE_KEY", "value": SECRET, "secret": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(!r.raw.contains(SECRET));
    put_var(
        &state,
        &dev,
        project,
        json!({ "key": "NODE_ENV", "value": "production", "secret": false }),
    )
    .await;
    let rows = list(&state, &dev, project).await;
    let secret = row(&rows, "STRIPE_KEY");
    assert_eq!(secret["value"], Value::Null);
    assert_eq!(secret["secret"], true);
    assert_eq!(secret["inherited"], false);
    assert_eq!(row(&rows, "NODE_ENV")["value"], "production");

    // Globale secrete : jamais renvoyee non plus (liste, creation, export).
    let g = create_global(
        &state,
        &admin,
        json!({ "key": "RESEND_API_KEY", "value": OTHER_SECRET, "secret": true,
                "environments": ["production"], "all_projects": false, "projects": [project.to_string()] }),
    )
    .await;
    assert_eq!(g["value"], Value::Null);
    let all = send(&state, &admin, "GET", "/api/variables", None).await;
    assert_eq!(all.status, 200, "{}", all.raw);
    assert!(!all.raw.contains(OTHER_SECRET));
    let rows = list(&state, &dev, project).await;
    let inherited = row(&rows, "RESEND_API_KEY");
    assert_eq!(inherited["value"], Value::Null);
    assert_eq!(inherited["inherited"], true);

    // Ni le journal d'audit.
    let audit: Vec<String> = sqlx::query_scalar("SELECT detail::text FROM audit_events")
        .fetch_all(&state.db)
        .await
        .unwrap();
    assert!(audit.iter().any(|d| d.contains("STRIPE_KEY")));
    assert!(
        audit
            .iter()
            .all(|d| !d.contains(SECRET) && !d.contains(OTHER_SECRET))
    );
}

/// Valeur claire d'un secret stocke (chiffre lie a sa ligne : etiquette
/// retiree, sans la verifier).
fn clear(state: &AppState, sealed: &[u8]) -> Vec<u8> {
    let framed = state.secrets.open(sealed).unwrap();
    let rest = framed
        .strip_prefix(b"ciphera-bound/1\n".as_slice())
        .expect("chiffre lie a sa ligne");
    let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
    rest[4 + len..].to_vec()
}

#[tokio::test]
async fn secret_stored_encrypted() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "STRIPE_KEY", "value": SECRET, "secret": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let (value, bytes) = sealed(&state, project, "STRIPE_KEY").await;
    assert_eq!(value, None);
    let bytes = bytes.expect("valeur chiffree");
    assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()));
    assert_eq!(clear(&state, &bytes).as_slice(), SECRET.as_bytes());

    let admin = login(&state, "admin").await;
    create_global(
        &state,
        &admin,
        json!({ "key": "RESEND_API_KEY", "value": OTHER_SECRET, "secret": true,
                "environments": ["production"], "all_projects": false, "projects": [project.to_string()] }),
    )
    .await;
    let (value, bytes): (Option<String>, Option<Vec<u8>>) = sqlx::query_as(
        "SELECT value, value_sealed FROM global_variables WHERE key = 'RESEND_API_KEY'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(value, None);
    let bytes = bytes.unwrap();
    assert!(
        !bytes
            .windows(OTHER_SECRET.len())
            .any(|w| w == OTHER_SECRET.as_bytes())
    );
    assert_eq!(clear(&state, &bytes).as_slice(), OTHER_SECRET.as_bytes());
}

#[tokio::test]
async fn empty_secret_update_keeps_previous() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    put_var(
        &state,
        &dev,
        project,
        json!({ "key": "STRIPE_KEY", "value": SECRET, "secret": true }),
    )
    .await;
    let open = |b: Option<Vec<u8>>| clear(&state, &b.unwrap());

    // « Laisser vide pour conserver » : valeur vide ou absente.
    for body in [
        json!({ "key": "STRIPE_KEY", "value": "", "secret": true }),
        json!({ "key": "STRIPE_KEY", "secret": true }),
    ] {
        let r = put_var(&state, &dev, project, body).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        assert_eq!(
            open(sealed(&state, project, "STRIPE_KEY").await.1),
            SECRET.as_bytes()
        );
    }
    // Renommage : la valeur suit.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "STRIPE_SECRET_KEY", "value": "", "secret": true, "previous_key": "STRIPE_KEY" }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        open(sealed(&state, project, "STRIPE_SECRET_KEY").await.1),
        SECRET.as_bytes()
    );
    // Mode .env : `CLE=` garde le secret, les cles absentes sont retirees.
    let r = send(
        &state,
        &dev,
        "PUT",
        &format!("/api/projects/{project}/variables/bulk?env=production"),
        Some(json!({ "content": "STRIPE_SECRET_KEY=  # secret\nPORT=3000\nQUOTED=\"a b\"\n" })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(!r.raw.contains(SECRET));
    assert_eq!(
        open(sealed(&state, project, "STRIPE_SECRET_KEY").await.1),
        SECRET.as_bytes()
    );
    let rows = list(&state, &dev, project).await;
    assert_eq!(row(&rows, "PORT")["value"], "3000");
    assert_eq!(row(&rows, "QUOTED")["value"], "a b");
    assert_eq!(row(&rows, "STRIPE_SECRET_KEY")["secret"], true);
    // Un secret ne devient jamais public sans nouvelle valeur.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "STRIPE_SECRET_KEY", "value": "", "secret": false }),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    // Globale : PATCH sans valeur garde le secret.
    let admin = login(&state, "admin").await;
    let g = create_global(
        &state,
        &admin,
        json!({ "key": "RESEND_API_KEY", "value": OTHER_SECRET, "secret": true,
                "environments": ["production"], "all_projects": false, "projects": [project.to_string()] }),
    )
    .await;
    let r = send(
        &state,
        &admin,
        "PATCH",
        &format!("/api/variables/{}", g["id"].as_str().unwrap()),
        Some(json!({ "value": "", "environments": ["production", "staging"] })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let bytes: Vec<u8> = sqlx::query_scalar(
        "SELECT value_sealed FROM global_variables WHERE key = 'RESEND_API_KEY'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(clear(&state, &bytes).as_slice(), OTHER_SECRET.as_bytes());
    assert_eq!(r.json()["environments"], json!(["production", "staging"]));
}

#[tokio::test]
async fn export_excludes_secrets() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let admin = login(&state, "admin").await;
    for body in [
        json!({ "key": "SENTRY_DSN", "value": "https://k@o1.ingest.sentry.io/7", "secret": false,
                "environments": ["production", "staging"], "all_projects": true, "projects": [] }),
        json!({ "key": "RESEND_API_KEY", "value": OTHER_SECRET, "secret": true,
                "environments": ["production"], "all_projects": false, "projects": [project.to_string()] }),
        json!({ "key": "LOG_LEVEL", "value": "debug", "secret": false,
                "environments": ["staging"], "all_projects": true, "projects": [] }),
    ] {
        create_global(&state, &admin, body).await;
    }
    let r = send(&state, &admin, "GET", "/api/variables/export", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(
        r.raw
            .contains("SENTRY_DSN=https://k@o1.ingest.sentry.io/7\n"),
        "{}",
        r.raw
    );
    assert!(r.raw.contains("LOG_LEVEL=debug\n"));
    assert!(
        !r.raw.contains("RESEND_API_KEY") && !r.raw.contains(OTHER_SECRET),
        "{}",
        r.raw
    );
    assert!(
        r.headers["content-disposition"]
            .to_str()
            .unwrap()
            .contains("ciphera-globales.env")
    );
    let prod = send(
        &state,
        &admin,
        "GET",
        "/api/variables/export?env=production",
        None,
    )
    .await;
    assert_eq!(prod.status, 200);
    assert!(prod.raw.contains("SENTRY_DSN=") && !prod.raw.contains("LOG_LEVEL"));
    assert!(!prod.raw.contains("RESEND_API_KEY"));
    // Export reserve aux administrateurs.
    let dev = login(&state, "developer").await;
    assert_eq!(
        send(&state, &dev, "GET", "/api/variables/export", None)
            .await
            .status,
        403
    );
}

#[tokio::test]
async fn invalid_key_422() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    let long = format!("A{}", "B".repeat(128));
    for key in ["lower", "1ABC", "A-B", "", long.as_str()] {
        let r = put_var(
            &state,
            &dev,
            project,
            json!({ "key": key, "value": "x", "secret": false }),
        )
        .await;
        assert_eq!(r.status, 422, "{key}: {}", r.raw);
    }
    let ok = format!("_{}", "A".repeat(127));
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": ok, "value": "x", "secret": false }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    // Valeur au plus 32 Kio.
    let big = "x".repeat(32 * 1024 + 1);
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "BIG", "value": big, "secret": true }),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "BIG", "value": "x".repeat(32 * 1024), "secret": false }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    // Mode .env : la ligne fautive est citee, rien n'est enregistre.
    let r = send(
        &state,
        &dev,
        "PUT",
        &format!("/api/projects/{project}/variables/bulk?env=production"),
        Some(json!({ "content": "GOOD=1\nbad-key=2\n" })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert!(r.raw.contains("2"), "{}", r.raw);
    assert!(
        list(&state, &dev, project)
            .await
            .iter()
            .all(|r| r["key"] != "GOOD")
    );
    // Globale.
    let admin = login(&state, "admin").await;
    let r = send(
        &state,
        &admin,
        "POST",
        "/api/variables",
        Some(json!({ "key": "no", "value": "x", "secret": false,
                     "environments": ["production"], "all_projects": true, "projects": [] })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    // Environnement inconnu du projet.
    let r = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{project}/variables?env=staging"),
        None,
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
}

#[tokio::test]
async fn variables_follow_the_role_matrix_and_csrf() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let path = format!("/api/projects/{project}/variables?env=production");
    let body = json!({ "key": "PORT", "value": "3000", "secret": false });
    let viewer = login(&state, "viewer").await;
    assert_eq!(send(&state, &viewer, "GET", &path, None).await.status, 403);
    let ops = login(&state, "ops").await;
    assert_eq!(send(&state, &ops, "GET", &path, None).await.status, 200);
    assert_eq!(
        send(&state, &ops, "PUT", &path, Some(body.clone()))
            .await
            .status,
        403
    );
    let dev = login(&state, "developer").await;
    // Sans jeton CSRF : refuse.
    let r = call(
        &state,
        "PUT",
        &path,
        Req {
            cookie: Some(&dev.0),
            body: Some(body.clone()),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(
        send(&state, &dev, "PUT", &path, Some(body)).await.status,
        200
    );
    let r = send(
        &state,
        &dev,
        "DELETE",
        &format!("/api/projects/{project}/variables/PORT?env=production"),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    // Globales : administrateurs seulement.
    assert_eq!(
        send(&state, &dev, "GET", "/api/variables", None)
            .await
            .status,
        403
    );
    let r = send(
        &state,
        &dev,
        "POST",
        "/api/variables",
        Some(json!({ "key": "A", "value": "1", "secret": false,
                     "environments": ["production"], "all_projects": true, "projects": [] })),
    )
    .await;
    assert_eq!(r.status, 403);
    let admin = login(&state, "admin").await;
    assert_eq!(
        send(&state, &admin, "GET", "/api/variables", None)
            .await
            .status,
        200
    );
}

// --- deploiement --------------------------------------------------------------

struct Agent {
    server: Uuid,
    rx: mpsc::Receiver<ControlToAgent>,
}

async fn attach_agent(state: &AppState) -> Agent {
    let server = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, cert_fingerprint) VALUES ($1, 'local', 'local', 'AA:BB')",
    )
    .bind(server)
    .execute(&state.db)
    .await
    .unwrap();
    let rx = state.agents.attach_channel(ServerId(server));
    Agent { server, rx }
}

impl Agent {
    fn orders(&mut self) -> Vec<ControlToAgent> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            out.push(m);
        }
        out
    }

    async fn progress(&self, state: &AppState, id: Uuid, stage: Stage, status: StageStatus) {
        orchestrator::on_agent_message(
            state,
            ServerId(self.server),
            AgentToControl::DeployProgress {
                deployment_id: DeploymentId(id),
                stage,
                status,
            },
        )
        .await;
    }
}

async fn run_jobs(state: &AppState) {
    while let Some(job) = jobs::claim(&state.db, &state.clock, "test").await.unwrap() {
        let id = job.id;
        match job.kind {
            JobKind::Deploy => orchestrator::handle_deploy(state, job).await.unwrap(),
            JobKind::Cleanup => retention::handle_cleanup(state, job).await.unwrap(),
            other => panic!("tache inattendue : {other}"),
        }
        jobs::complete(&state.db, &state.clock, id, "test")
            .await
            .unwrap();
    }
}

/// Deploiement complet (build puis deploiement simules) ; renvoie l'ordre
/// `Deploy` recu par l'agent.
async fn deploy(state: &AppState, agent: &mut Agent, project: Uuid) -> DeploySpec {
    let dev = login(state, "developer").await;
    let r = send(
        state,
        &dev,
        "POST",
        &format!("/api/projects/{project}/deployments"),
        Some(json!({ "environment": "production" })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let id = Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap();
    run_jobs(state).await;
    agent.orders();
    agent
        .progress(state, id, Stage::Image, StageStatus::Started)
        .await;
    agent
        .progress(state, id, Stage::Image, StageStatus::Succeeded)
        .await;
    let spec = agent
        .orders()
        .into_iter()
        .find_map(|o| match o {
            ControlToAgent::Deploy(spec) => Some(spec),
            _ => None,
        })
        .expect("ordre Deploy");
    for stage in [Stage::Start, Stage::Healthcheck, Stage::Switch] {
        agent.progress(state, id, stage, StageStatus::Started).await;
        agent
            .progress(state, id, stage, StageStatus::Succeeded)
            .await;
    }
    spec
}

fn env_of(spec: &DeploySpec) -> Vec<(String, String)> {
    spec.env
        .iter()
        .map(|v| (v.key.clone(), v.value.expose().to_string()))
        .collect()
}

#[tokio::test]
async fn project_overrides_global() {
    let (state, _pg) = common::state().await;
    let mut agent = attach_agent(&state).await;
    let project = image_project(&state, "web").await;
    let other = image_project(&state, "billing").await;
    let admin = login(&state, "admin").await;
    let dev = login(&state, "developer").await;
    for body in [
        json!({ "key": "LOG_LEVEL", "value": "info", "secret": false,
                "environments": ["production", "staging"], "all_projects": true, "projects": [] }),
        json!({ "key": "SENTRY_DSN", "value": "https://k@sentry/1", "secret": false,
                "environments": ["production"], "all_projects": true, "projects": [] }),
        json!({ "key": "RESEND_API_KEY", "value": OTHER_SECRET, "secret": true,
                "environments": ["production"], "all_projects": false, "projects": [project.to_string()] }),
        json!({ "key": "BILLING_ONLY", "value": "1", "secret": false,
                "environments": ["production"], "all_projects": false, "projects": [other.to_string()] }),
        json!({ "key": "STAGING_ONLY", "value": "1", "secret": false,
                "environments": ["staging"], "all_projects": true, "projects": [] }),
    ] {
        create_global(&state, &admin, body).await;
    }
    put_var(
        &state,
        &dev,
        project,
        json!({ "key": "LOG_LEVEL", "value": "debug", "secret": false }),
    )
    .await;
    put_var(
        &state,
        &dev,
        project,
        json!({ "key": "STRIPE_KEY", "value": SECRET, "secret": true }),
    )
    .await;

    let rows = list(&state, &dev, project).await;
    let keys: Vec<&str> = rows.iter().map(|r| r["key"].as_str().unwrap()).collect();
    assert_eq!(
        keys.iter().filter(|k| **k == "LOG_LEVEL").count(),
        1,
        "{keys:?}"
    );
    assert!(
        !keys.contains(&"BILLING_ONLY") && !keys.contains(&"STAGING_ONLY"),
        "{keys:?}"
    );
    let log = row(&rows, "LOG_LEVEL");
    assert_eq!(
        (log["value"].as_str(), log["inherited"].as_bool()),
        (Some("debug"), Some(false))
    );
    assert_eq!(row(&rows, "SENTRY_DSN")["inherited"], true);
    assert_eq!(row(&rows, "SENTRY_DSN")["value"], "https://k@sentry/1");
    assert_eq!(row(&rows, "RESEND_API_KEY")["inherited"], true);
    // Rien n'est encore deploye : tout est a appliquer.
    assert!(rows.iter().all(|r| r["pending_apply"] == true), "{rows:?}");

    // Injection a l'envoi, secrets dechiffres, le projet l'emporte.
    let spec = deploy(&state, &mut agent, project).await;
    let mut env = env_of(&spec);
    env.sort();
    assert_eq!(
        env,
        vec![
            ("LOG_LEVEL".to_string(), "debug".to_string()),
            ("RESEND_API_KEY".to_string(), OTHER_SECRET.to_string()),
            ("SENTRY_DSN".to_string(), "https://k@sentry/1".to_string()),
            ("STRIPE_KEY".to_string(), SECRET.to_string()),
        ]
    );
    // Les valeurs ne passent pas par la base des deploiements.
    let stored: Vec<String> = sqlx::query_scalar("SELECT row_to_json(d)::text FROM deployments d")
        .fetch_all(&state.db)
        .await
        .unwrap();
    assert!(
        stored
            .iter()
            .all(|d| !d.contains(SECRET) && !d.contains(OTHER_SECRET))
    );

    // Deploye : plus rien en attente ; une modification l'est de nouveau.
    let rows = list(&state, &dev, project).await;
    assert!(rows.iter().all(|r| r["pending_apply"] == false), "{rows:?}");
    put_var(
        &state,
        &dev,
        project,
        json!({ "key": "PORT", "value": "3000", "secret": false }),
    )
    .await;
    let rows = list(&state, &dev, project).await;
    assert_eq!(row(&rows, "PORT")["pending_apply"], true);
    assert_eq!(row(&rows, "LOG_LEVEL")["pending_apply"], false);

    // L'autre projet herite de sa propre selection.
    let spec = deploy(&state, &mut agent, other).await;
    let keys: Vec<String> = env_of(&spec).into_iter().map(|(k, _)| k).collect();
    assert!(
        keys.contains(&"BILLING_ONLY".to_string()) && !keys.contains(&"RESEND_API_KEY".to_string())
    );
}

#[tokio::test]
async fn secret_added_mid_stream_is_masked() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    let admin = login(&state, "admin").await;
    let target = LogTarget::Deployment(DeploymentId::new());
    let mut sub = state.logs.subscribe(
        Source {
            target,
            project,
            container: "build".into(),
            follow: None,
            origin: None,
        },
        0,
    );
    let line = |text: &str| {
        AgentToControl::LogLine(LogLine {
            target,
            stream: LogStream::Stdout,
            timestamp_ms: 1,
            line: text.to_string(),
        })
    };
    let server = ServerId(Uuid::new_v4());
    state.logs.assign_build(target, server);
    state
        .logs
        .dispatch(server, &line(&format!("avant {SECRET}")))
        .await;
    assert_eq!(sub.next().await.unwrap().message, format!("avant {SECRET}"));

    // Secret du projet ajoute pendant le flux : masque des la ligne suivante.
    put_var(
        &state,
        &dev,
        project,
        json!({ "key": "STRIPE_KEY", "value": SECRET, "secret": true }),
    )
    .await;
    state
        .logs
        .dispatch(server, &line(&format!("apres {SECRET}")))
        .await;
    assert_eq!(sub.next().await.unwrap().message, format!("apres {MASK}"));

    // Globale secrete qui s'applique au projet : de meme.
    create_global(
        &state,
        &admin,
        json!({ "key": "RESEND_API_KEY", "value": OTHER_SECRET, "secret": true,
                "environments": ["production"], "all_projects": false, "projects": [project.to_string()] }),
    )
    .await;
    state
        .logs
        .dispatch(server, &line(&format!("cle {OTHER_SECRET}")))
        .await;
    assert_eq!(sub.next().await.unwrap().message, format!("cle {MASK}"));
}

async fn pending(state: &AppState, s: &Session, project: Uuid) -> bool {
    let r = send(
        state,
        s,
        "GET",
        &format!("/api/projects/{project}/variables/status?env=production"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    r.json()["pending_apply"].as_bool().unwrap()
}

#[tokio::test]
async fn deletions_and_narrowed_scope_mark_pending() {
    let (state, _pg) = common::state().await;
    let mut agent = attach_agent(&state).await;
    let project = image_project(&state, "web").await;
    let other = image_project(&state, "billing").await;
    let admin = login(&state, "admin").await;
    let dev = login(&state, "developer").await;
    let ops = login(&state, "ops").await;
    for key in ["A_KEY", "B_KEY"] {
        put_var(
            &state,
            &dev,
            project,
            json!({ "key": key, "value": "1", "secret": false }),
        )
        .await;
    }
    let all = create_global(
        &state,
        &admin,
        json!({ "key": "G_ALL", "value": "1", "secret": false,
                "environments": ["production"], "all_projects": true, "projects": [] }),
    )
    .await;
    let scoped = create_global(
        &state,
        &admin,
        json!({ "key": "G_SCOPED", "value": "1", "secret": false,
                "environments": ["production"], "all_projects": false,
                "projects": [project.to_string()] }),
    )
    .await;
    assert!(pending(&state, &ops, project).await);
    deploy(&state, &mut agent, project).await;
    assert!(!pending(&state, &ops, project).await);

    // Suppression d'une variable du projet.
    let r = send(
        &state,
        &dev,
        "DELETE",
        &format!("/api/projects/{project}/variables/A_KEY?env=production"),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let rows = list(&state, &dev, project).await;
    assert!(rows.iter().all(|r| r["pending_apply"] == false), "{rows:?}");
    assert!(pending(&state, &ops, project).await);
    deploy(&state, &mut agent, project).await;
    assert!(!pending(&state, &ops, project).await);

    // Retrait par le mode .env ; un contenu identique ne change rien.
    let bulk = |content: &str| json!({ "content": content });
    let r = send(
        &state,
        &dev,
        "PUT",
        &format!("/api/projects/{project}/variables/bulk?env=production"),
        Some(bulk("B_KEY=1\n")),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(!pending(&state, &ops, project).await);
    let r = send(
        &state,
        &dev,
        "PUT",
        &format!("/api/projects/{project}/variables/bulk?env=production"),
        Some(bulk("")),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(pending(&state, &ops, project).await);
    deploy(&state, &mut agent, project).await;
    assert!(!pending(&state, &ops, project).await);

    // Globale supprimee.
    let r = send(
        &state,
        &admin,
        "DELETE",
        &format!("/api/variables/{}", all["id"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert!(pending(&state, &ops, project).await);
    assert!(pending(&state, &ops, other).await);
    deploy(&state, &mut agent, project).await;
    assert!(!pending(&state, &ops, project).await);

    // Portee d'une globale reduite : le projet retire est concerne.
    let r = send(
        &state,
        &admin,
        "PATCH",
        &format!("/api/variables/{}", scoped["id"].as_str().unwrap()),
        Some(json!({ "all_projects": false, "projects": [other.to_string()] })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let rows = list(&state, &dev, project).await;
    assert!(rows.iter().all(|r| r["key"] != "G_SCOPED"), "{rows:?}");
    assert!(pending(&state, &ops, project).await);
    let spec = deploy(&state, &mut agent, project).await;
    assert!(env_of(&spec).iter().all(|(k, _)| k != "G_SCOPED"));
    assert!(!pending(&state, &ops, project).await);
}

#[tokio::test]
async fn change_between_resolve_and_send_stays_pending() {
    let (state, _pg) = common::state().await;
    let mut agent = attach_agent(&state).await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    put_var(
        &state,
        &dev,
        project,
        json!({ "key": "PORT", "value": "3000", "secret": false }),
    )
    .await;
    deploy(&state, &mut agent, project).await;
    // L'heure de lecture des variables est notee a l'envoi.
    let (resolved, sent): (Option<f64>, Option<f64>) = sqlx::query_as(
        "SELECT extract(epoch FROM variables_resolved_at)::float8, \
                extract(epoch FROM deploy_sent_at)::float8 \
         FROM deployments WHERE project_id = $1",
    )
    .bind(project)
    .fetch_one(&state.db)
    .await
    .unwrap();
    let (resolved, sent) = (resolved.unwrap(), sent.unwrap());
    assert!(resolved <= sent);
    // Modification arrivee entre la lecture et l'envoi : pas appliquee.
    sqlx::query(
        "UPDATE deployments SET variables_resolved_at = variables_resolved_at - interval '10 seconds' \
         WHERE project_id = $1",
    )
    .bind(project)
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE project_variables SET updated_at = d.variables_resolved_at + interval '5 seconds' \
         FROM deployments d WHERE d.project_id = $1",
    )
    .bind(project)
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE environments SET variables_changed_at = d.variables_resolved_at + interval '5 seconds' \
         FROM deployments d WHERE d.project_id = $1 AND environments.id = d.environment_id",
    )
    .bind(project)
    .execute(&state.db)
    .await
    .unwrap();
    let rows = list(&state, &dev, project).await;
    assert_eq!(row(&rows, "PORT")["pending_apply"], true);
    assert!(pending(&state, &dev, project).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_committed_during_resolution_is_sent_or_pending() {
    let (state, _pg) = common::state().await;
    let mut agent = attach_agent(&state).await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    put_var(
        &state,
        &dev,
        project,
        json!({ "key": "PORT", "value": "3000", "secret": false }),
    )
    .await;
    let r = send(
        &state,
        &dev,
        "POST",
        &format!("/api/projects/{project}/deployments"),
        Some(json!({ "environment": "production" })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let id = Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap();
    run_jobs(&state).await;
    agent
        .progress(&state, id, Stage::Image, StageStatus::Started)
        .await;
    agent.orders();

    // Ecriture en cours : environnement verrouille, horodatee (`now()` du
    // debut de sa transaction) AVANT la lecture des variables par l'envoi.
    // `FOR NO KEY UPDATE` : le verrou le plus faible qui exclut `FOR SHARE`
    // (le `FOR UPDATE` des ecritures reelles bloque aussi, par ailleurs, la
    // mise a jour du deploiement sur ce chemin ; le test vise le verrou de
    // `send_deploy` seul).
    let mut writer = state.db.begin().await.unwrap();
    let environment: Uuid = sqlx::query_scalar(
        "SELECT id FROM environments WHERE project_id = $1 AND name = 'production' FOR NO KEY UPDATE",
    )
    .bind(project)
    .fetch_one(&mut *writer)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE project_variables SET value = '4000', updated_at = now() WHERE environment_id = $1",
    )
    .bind(environment)
    .execute(&mut *writer)
    .await
    .unwrap();
    sqlx::query("UPDATE environments SET variables_changed_at = now() WHERE id = $1")
        .bind(environment)
        .execute(&mut *writer)
        .await
        .unwrap();

    // Image prete : l'envoi attend la fin de l'ecriture.
    let sender = {
        let state = state.clone();
        let server = ServerId(agent.server);
        tokio::spawn(async move {
            orchestrator::on_agent_message(
                &state,
                server,
                AgentToControl::DeployProgress {
                    deployment_id: DeploymentId(id),
                    stage: Stage::Image,
                    status: StageStatus::Succeeded,
                },
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !agent
            .orders()
            .iter()
            .any(|o| matches!(o, ControlToAgent::Deploy(_))),
        "Deploy envoye pendant une ecriture de variables"
    );
    writer.commit().await.unwrap();
    sender.await.unwrap();
    let spec = agent
        .orders()
        .into_iter()
        .find_map(|o| match o {
            ControlToAgent::Deploy(spec) => Some(spec),
            _ => None,
        })
        .expect("ordre Deploy");
    // La valeur ecrite est celle envoyee : « appliquee » a raison.
    assert_eq!(
        env_of(&spec),
        vec![("PORT".to_string(), "4000".to_string())]
    );
    for stage in [Stage::Start, Stage::Healthcheck, Stage::Switch] {
        agent
            .progress(&state, id, stage, StageStatus::Started)
            .await;
        agent
            .progress(&state, id, stage, StageStatus::Succeeded)
            .await;
    }
    assert!(!pending(&state, &dev, project).await);
}

/// Environnement `production` d'un projet : (identifiant, nom).
async fn production(state: &AppState, project: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT id FROM environments WHERE project_id = $1 AND name = 'production'")
        .bind(project)
        .fetch_one(&state.db)
        .await
        .unwrap()
}

/// Valeurs resolues pour un deploiement de la production du projet, ou la
/// cle du secret illisible.
async fn resolved(state: &AppState, project: Uuid) -> Result<Vec<(String, String)>, String> {
    use control_plane::domain::variables::{self, ResolveError};
    let env = production(state, project).await;
    let mut conn = state.db.acquire().await.unwrap();
    match variables::resolve_env(&mut conn, &state.secrets, project, env, "production").await {
        Ok(vars) => Ok(vars
            .iter()
            .map(|v| (v.key.clone(), v.value.expose().to_string()))
            .collect()),
        Err(ResolveError::Unreadable(key)) => Err(key),
        Err(e) => panic!("{e}"),
    }
}

/// Un secret chiffre est lie a sa ligne (environnement et cle, ou globale) :
/// copie dans une autre ligne, il ne s'ouvre plus. Renomme par l'API, il
/// est rechiffre pour sa nouvelle cle.
#[tokio::test]
async fn sealed_secret_is_bound_to_its_row() {
    let (state, _pg) = common::state().await;
    let web = image_project(&state, "web").await;
    let billing = image_project(&state, "billing").await;
    let dev = login(&state, "developer").await;
    for (project, value) in [(web, SECRET), (billing, OTHER_SECRET)] {
        let r = put_var(
            &state,
            &dev,
            project,
            json!({ "key": "STRIPE_KEY", "value": value, "secret": true }),
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.raw);
    }
    // Rename sans nouvelle valeur : valeur gardee, rechiffree.
    let r = put_var(
        &state,
        &dev,
        web,
        json!({ "key": "STRIPE_SECRET", "previous_key": "STRIPE_KEY", "secret": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        resolved(&state, web).await.unwrap(),
        vec![("STRIPE_SECRET".to_string(), SECRET.to_string())]
    );
    // Chiffre de web copie dans la ligne de billing : refuse.
    let (_, stolen) = sealed(&state, web, "STRIPE_SECRET").await;
    sqlx::query(
        "UPDATE project_variables SET value_sealed = $2 \
         WHERE environment_id = $1 AND key = 'STRIPE_KEY'",
    )
    .bind(production(&state, billing).await)
    .bind(stolen.unwrap())
    .execute(&state.db)
    .await
    .unwrap();
    assert_eq!(
        resolved(&state, billing).await,
        Err("STRIPE_KEY".to_string())
    );
    // Meme cle, meme environnement, autre nom : refuse aussi.
    let (_, own) = sealed(&state, web, "STRIPE_SECRET").await;
    let r = put_var(
        &state,
        &dev,
        web,
        json!({ "key": "OTHER_KEY", "value": "x", "secret": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    sqlx::query(
        "UPDATE project_variables SET value_sealed = $2 \
         WHERE environment_id = $1 AND key = 'OTHER_KEY'",
    )
    .bind(production(&state, web).await)
    .bind(own.unwrap())
    .execute(&state.db)
    .await
    .unwrap();
    assert_eq!(resolved(&state, web).await, Err("OTHER_KEY".to_string()));

    // Globale : liee a son identifiant.
    let admin = login(&state, "admin").await;
    let mut ids = Vec::new();
    for (key, value) in [("GLOBAL_A", SECRET), ("GLOBAL_B", OTHER_SECRET)] {
        let g = create_global(
            &state,
            &admin,
            json!({ "key": key, "value": value, "secret": true,
                    "environments": ["production"], "all_projects": false,
                    "projects": [billing.to_string()] }),
        )
        .await;
        ids.push(Uuid::parse_str(g["id"].as_str().unwrap()).unwrap());
    }
    sqlx::query("DELETE FROM project_variables")
        .execute(&state.db)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE global_variables SET value_sealed = \
         (SELECT value_sealed FROM global_variables WHERE id = $1) WHERE id = $2",
    )
    .bind(ids[0])
    .bind(ids[1])
    .execute(&state.db)
    .await
    .unwrap();
    assert_eq!(resolved(&state, billing).await, Err("GLOBAL_B".to_string()));
}

/// Chiffres d'avant la liaison (age seul) : rechiffres lies a leur ligne une
/// seule fois au demarrage ; un chiffre non lie introduit ensuite est refuse.
#[tokio::test]
async fn legacy_ciphertexts_are_rebound_once() {
    use control_plane::domain::variables;
    let (state, _pg) = common::state().await;
    let web = image_project(&state, "web").await;
    let env = production(&state, web).await;
    let global = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO project_variables (id, environment_id, key, secret, value_sealed, updated_at) \
         VALUES ($1, $2, 'OLD_SECRET', true, $3, now())",
    )
    .bind(Uuid::new_v4())
    .bind(env)
    .bind(state.secrets.seal(SECRET.as_bytes()).unwrap())
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO global_variables (id, key, secret, value_sealed, environments, all_projects, updated_at) \
         VALUES ($1, 'OLD_GLOBAL', true, $2, '{production}', false, now())",
    )
    .bind(global)
    .bind(state.secrets.seal(OTHER_SECRET.as_bytes()).unwrap())
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO global_variable_projects (variable_id, project_id) VALUES ($1, $2)")
        .bind(global)
        .bind(web)
        .execute(&state.db)
        .await
        .unwrap();
    assert_eq!(
        variables::rebind_all(&state.db, &state.secrets)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        resolved(&state, web).await.unwrap(),
        vec![
            ("OLD_GLOBAL".to_string(), OTHER_SECRET.to_string()),
            ("OLD_SECRET".to_string(), SECRET.to_string()),
        ]
    );
    // Deja fait : un chiffre non lie introduit ensuite n'est pas rechiffre.
    sqlx::query("UPDATE project_variables SET value_sealed = $1 WHERE key = 'OLD_SECRET'")
        .bind(state.secrets.seal(SECRET.as_bytes()).unwrap())
        .execute(&state.db)
        .await
        .unwrap();
    assert_eq!(
        variables::rebind_all(&state.db, &state.secrets)
            .await
            .unwrap(),
        0
    );
    assert_eq!(resolved(&state, web).await, Err("OLD_SECRET".to_string()));
}

async fn bulk(state: &AppState, s: &Session, project: Uuid, content: &str) -> Reply {
    send(
        state,
        s,
        "PUT",
        &format!("/api/projects/{project}/variables/bulk?env=production"),
        Some(json!({ "content": content })),
    )
    .await
}

#[tokio::test]
async fn import_secret_flag_on_existing_public_key_seals() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "API_KEY", "value": "public-value", "secret": false }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    // `# secret` sur une cle deja publique : scellee, jamais renvoyee.
    let r = bulk(
        &state,
        &dev,
        project,
        &format!("API_KEY={SECRET} # secret\n"),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(!r.raw.contains(SECRET));
    let rows = list(&state, &dev, project).await;
    assert_eq!(row(&rows, "API_KEY")["secret"], true);
    assert_eq!(row(&rows, "API_KEY")["value"], Value::Null);
    let (value, bytes) = sealed(&state, project, "API_KEY").await;
    assert_eq!(value, None);
    assert_eq!(clear(&state, &bytes.unwrap()).as_slice(), SECRET.as_bytes());
    // Un secret existant reste secret sans le commentaire.
    let r = bulk(&state, &dev, project, "API_KEY=autre-valeur-secrete\n").await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(!r.raw.contains("autre-valeur-secrete"));
    assert_eq!(sealed(&state, project, "API_KEY").await.0, None);
}

/// Secret de plusieurs lignes : la valeur entiere et chacune de ses lignes.
fn multi_line_secret(lines: usize, tag: &str) -> String {
    (0..lines)
        .map(|i| format!("{tag}-{i:05}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn fragment_cap_refused() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    let admin = login(&state, "admin").await;
    // 999 lignes + la valeur entiere : 1 000 fragments, accepte.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "BIG_KEY", "value": multi_line_secret(999, "ligne"), "secret": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    // Un de plus : refuse, rien n'est ecrit.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "EXTRA", "value": "encore-un-secret", "secret": true }),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert!(r.raw.contains("1000"), "{}", r.raw);
    assert!(
        list(&state, &dev, project)
            .await
            .iter()
            .all(|v| v["key"] != "EXTRA")
    );
    // Import `.env` : meme plafond.
    let r = bulk(
        &state,
        &dev,
        project,
        "BIG_KEY=\nEXTRA=encore-un-secret # secret\n",
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    // Une globale secrete qui s'applique au projet compte aussi.
    let r = send(
        &state,
        &admin,
        "POST",
        "/api/variables",
        Some(
            json!({ "key": "GLOBAL_SECRET", "value": "globale-secrete", "secret": true,
                     "environments": ["production"], "all_projects": true, "projects": [] }),
        ),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM global_variables")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    // Une valeur publique ne compte pas.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "PUBLIC", "value": "valeur-publique", "secret": false }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
}

#[tokio::test]
async fn env_bytes_cap_refused_at_write() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    let big = "a".repeat(vars_max_value());
    for i in 0..31 {
        let r = put_var(
            &state,
            &dev,
            project,
            json!({ "key": format!("K{i:02}"), "value": big, "secret": false }),
        )
        .await;
        assert_eq!(r.status, 200, "{}", &r.raw[..r.raw.len().min(200)]);
    }
    // Au-dela de 1 Mio pour l'environnement : refuse des l'ecriture.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "K31", "value": big, "secret": true }),
    )
    .await;
    assert_eq!(r.status, 422, "{}", &r.raw[..r.raw.len().min(200)]);
    assert!(r.raw.contains("1 Mio"), "{}", r.raw);
    let exists: Option<bool> =
        sqlx::query_scalar("SELECT true FROM project_variables WHERE key = 'K31'")
            .fetch_optional(&state.db)
            .await
            .unwrap();
    assert_eq!(exists, None);
}

fn vars_max_value() -> usize {
    control_plane::domain::variables::MAX_VALUE_BYTES
}

#[tokio::test]
async fn short_secret_warning() {
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    let admin = login(&state, "admin").await;
    let warned =
        |rows: &[Value], key: &str| row(rows, key)["warnings"] == json!(["too_short_to_redact"]);

    // Secret de moins de 4 caracteres : accepte, avec avertissement.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "PIN", "value": "123", "secret": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let rows = r.json().as_array().unwrap().clone();
    assert!(warned(&rows, "PIN"), "{rows:?}");
    assert_eq!(row(&rows, "PIN")["value"], Value::Null);
    // Ni pour une valeur publique, ni pour un secret assez long, ni a la lecture.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "SHORT", "value": "ab", "secret": false }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(
        row(r.json().as_array().unwrap(), "SHORT")
            .get("warnings")
            .is_none()
    );
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "LONG", "value": "abcd", "secret": true }),
    )
    .await;
    assert!(
        row(r.json().as_array().unwrap(), "LONG")
            .get("warnings")
            .is_none()
    );
    let rows = list(&state, &dev, project).await;
    assert!(rows.iter().all(|v| v.get("warnings").is_none()));
    // Import `.env`.
    let r = bulk(
        &state,
        &dev,
        project,
        "PIN=\nSHORT=ab\nLONG=\nCODE=xy # secret\n",
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let rows = r.json().as_array().unwrap().clone();
    assert!(warned(&rows, "CODE"), "{rows:?}");
    assert!(row(&rows, "PIN").get("warnings").is_none());
    // Globale.
    let r = send(
        &state,
        &admin,
        "POST",
        "/api/variables",
        Some(json!({ "key": "G_PIN", "value": "42", "secret": true,
                     "environments": ["production"], "all_projects": false, "projects": [project.to_string()] })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.json()["warnings"], json!(["too_short_to_redact"]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_writes_cannot_exceed_caps() {
    use control_plane::domain::variables::{self as vars, Wanted};
    let (state, _pg) = common::state().await;
    let project = image_project(&state, "web").await;
    let dev = login(&state, "developer").await;
    // 998 lignes + la valeur entiere : 999 fragments.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "BIG_KEY", "value": multi_line_secret(998, "ligne"), "secret": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let staging = Uuid::new_v4();
    sqlx::query("INSERT INTO environments (id, project_id, name) VALUES ($1, $2, 'staging')")
        .bind(staging)
        .bind(project)
        .execute(&state.db)
        .await
        .unwrap();
    let actor: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE role = 'developer' LIMIT 1")
        .fetch_one(&state.db)
        .await
        .unwrap();

    // Ecriture A (staging) : le 1 000e fragment, verifiee, pas encore validee.
    let mut tx = state.db.begin().await.unwrap();
    vars::lock_environment(&mut tx, staging).await.unwrap();
    let written = vars::put(
        &mut tx,
        &state.secrets,
        staging,
        "EXTRA_A",
        None,
        Wanted {
            value: Some("secret-de-staging"),
            secret: true,
        },
        actor,
        state.clock.unix_secs(),
    )
    .await
    .unwrap();
    assert!(written.changed);
    vars::check_caps(
        &mut tx,
        &state.secrets,
        project,
        &[(staging, "staging".into())],
    )
    .await
    .unwrap();

    // Ecriture B (production, autre environnement) : attend la fin de A.
    let (state_b, dev_b) = (state.clone(), dev.clone());
    let b = tokio::spawn(async move {
        put_var(
            &state_b,
            &dev_b,
            project,
            json!({ "key": "EXTRA_B", "value": "secret-de-production", "secret": true }),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!b.is_finished(), "la verification de B n'a pas attendu A");
    tx.commit().await.unwrap();
    // B voit A validee : 1 001 fragments, refusee.
    let r = b.await.unwrap();
    assert_eq!(r.status, 422, "{}", r.raw);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM project_variables v JOIN environments e ON e.id = v.environment_id \
         WHERE e.project_id = $1 AND v.secret",
    )
    .bind(project)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn overlapping_global_scope_refused() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let (a, b) = (
        image_project(&state, "alpha").await,
        image_project(&state, "bravo").await,
    );
    let global = |key: &str, envs: Value, all: bool, projects: Vec<Uuid>| {
        json!({ "key": key, "value": "1", "secret": false, "environments": envs,
                "all_projects": all,
                "projects": projects.iter().map(Uuid::to_string).collect::<Vec<_>>() })
    };
    let first = create_global(
        &state,
        &admin,
        global("REGION", json!(["production"]), false, vec![a]),
    )
    .await;
    let overlap = |r: &Reply| {
        assert_eq!(r.status, 422, "{}", r.raw);
        assert_eq!(
            r.json()["error"]["code"],
            "variable_scope_overlap",
            "{}",
            r.raw
        );
    };
    // Meme cle, meme environnement, projet commun ou tous les projets.
    for body in [
        global(
            "REGION",
            json!(["production", "staging"]),
            false,
            vec![a, b],
        ),
        global("REGION", json!(["production"]), true, vec![]),
    ] {
        overlap(&send(&state, &admin, "POST", "/api/variables", Some(body)).await);
    }
    // Portees disjointes (autre projet, autre environnement, autre cle) : ok.
    for body in [
        global("REGION", json!(["production"]), false, vec![b]),
        global("REGION", json!(["staging"]), false, vec![a]),
        global("OTHER_KEY", json!(["production"]), true, vec![]),
    ] {
        create_global(&state, &admin, body).await;
    }
    // Modifier une globale sans changer sa portee ne se heurte pas a elle-meme.
    let id = first["id"].as_str().unwrap();
    let r = send(
        &state,
        &admin,
        "PATCH",
        &format!("/api/variables/{id}"),
        Some(json!({ "value": "2" })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    // Elargir la portee vers une autre globale de la meme cle : refuse.
    let r = send(
        &state,
        &admin,
        "PATCH",
        &format!("/api/variables/{id}"),
        Some(json!({ "all_projects": true })),
    )
    .await;
    overlap(&r);
}

#[tokio::test]
async fn secret_all_projects_refused() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let p = image_project(&state, "alpha").await;
    let refused = |r: &Reply| {
        assert_eq!(r.status, 422, "{}", r.raw);
        assert_eq!(r.json()["error"]["code"], "validation_failed", "{}", r.raw);
        assert!(!r.raw.contains(SECRET));
    };
    // Creation : un secret doit nommer ses projets.
    let r = send(
        &state,
        &admin,
        "POST",
        "/api/variables",
        Some(json!({ "key": "TOKEN", "value": SECRET, "secret": true,
                     "environments": ["production"], "all_projects": true, "projects": [] })),
    )
    .await;
    refused(&r);
    // Un secret par projet reste accepte.
    let secret = create_global(
        &state,
        &admin,
        json!({ "key": "TOKEN", "value": SECRET, "secret": true,
                "environments": ["production"], "all_projects": false,
                "projects": [p.to_string()] }),
    )
    .await;
    // Modification : elargir un secret a tous les projets est refuse.
    let id = secret["id"].as_str().unwrap();
    let r = send(
        &state,
        &admin,
        "PATCH",
        &format!("/api/variables/{id}"),
        Some(json!({ "all_projects": true })),
    )
    .await;
    refused(&r);
    // Une publique pour tous les projets ne devient pas secrete sans projets.
    let public = create_global(
        &state,
        &admin,
        json!({ "key": "REGION", "value": "eu", "secret": false,
                "environments": ["production"], "all_projects": true, "projects": [] }),
    )
    .await;
    let id = public["id"].as_str().unwrap();
    let r = send(
        &state,
        &admin,
        "PATCH",
        &format!("/api/variables/{id}"),
        Some(json!({ "secret": true, "value": OTHER_SECRET })),
    )
    .await;
    refused(&r);
    // La base elle-meme refuse la combinaison.
    let direct = sqlx::query(
        "INSERT INTO global_variables (id, key, secret, value_sealed, environments, all_projects, updated_at) \
         VALUES ($1, 'RAW', true, '\x00', ARRAY['production'], true, now())",
    )
    .bind(Uuid::new_v4())
    .execute(&state.db)
    .await;
    assert!(direct.is_err(), "secret pour tous les projets accepte");
}

#[tokio::test]
async fn developer_cannot_list_globals() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    create_global(
        &state,
        &admin,
        json!({ "key": "REGION", "value": "eu", "secret": false,
                "environments": ["production"], "all_projects": true, "projects": [] }),
    )
    .await;
    for role in ["developer", "ops"] {
        let s = login(&state, role).await;
        let r = send(&state, &s, "GET", "/api/variables", None).await;
        assert_eq!(r.status, 403, "{role}: {}", r.raw);
        assert!(!r.raw.contains("REGION"), "{role}: {}", r.raw);
    }
    let r = send(&state, &admin, "GET", "/api/variables", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
}

#[tokio::test]
async fn project_view_shows_inherited_globals() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let (a, b) = (
        image_project(&state, "alpha").await,
        image_project(&state, "bravo").await,
    );
    create_global(
        &state,
        &admin,
        json!({ "key": "REGION", "value": "eu-west", "secret": false,
                "environments": ["production"], "all_projects": true, "projects": [] }),
    )
    .await;
    create_global(
        &state,
        &admin,
        json!({ "key": "TOKEN", "value": SECRET, "secret": true,
                "environments": ["production"], "all_projects": false,
                "projects": [a.to_string()] }),
    )
    .await;
    // Tous les roles qui lisent le projet voient les cles heritees ; la valeur
    // d'un secret n'est jamais renvoyee.
    for role in ["developer", "ops", "admin"] {
        let s = login(&state, role).await;
        let rows = list(&state, &s, a).await;
        let region = row(&rows, "REGION");
        assert_eq!(region["inherited"], true, "{role}");
        assert_eq!(region["value"], "eu-west", "{role}");
        let token = row(&rows, "TOKEN");
        assert_eq!(token["inherited"], true, "{role}");
        assert_eq!(token["secret"], true, "{role}");
        assert!(token["value"].is_null(), "{role}");
    }
    // Un projet hors de la portee du secret ne le voit pas.
    let dev = login(&state, "developer").await;
    let rows = list(&state, &dev, b).await;
    assert!(rows.iter().all(|r| r["key"] != "TOKEN"), "{rows:?}");
    assert_eq!(row(&rows, "REGION")["inherited"], true);
}

/// Globales qui s'appliqueraient a un nom d'environnement pas encore cree
/// (F1 de la revue de la tranche 2) : compteurs seulement, jamais de cle ni
/// de valeur ; lecture des variables (ops et plus), pas le lecteur.
#[tokio::test]
async fn globals_reach_counts_without_keys_or_values() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let (a, b) = (
        image_project(&state, "alpha").await,
        image_project(&state, "bravo").await,
    );
    create_global(
        &state,
        &admin,
        json!({ "key": "REGION", "value": "eu-west", "secret": false,
                "environments": ["staging"], "all_projects": true, "projects": [] }),
    )
    .await;
    create_global(
        &state,
        &admin,
        json!({ "key": "TOKEN", "value": SECRET, "secret": true,
                "environments": ["staging", "production"], "all_projects": false,
                "projects": [a.to_string()] }),
    )
    .await;
    create_global(
        &state,
        &admin,
        json!({ "key": "OTHER", "value": "x", "secret": false,
                "environments": ["preview"], "all_projects": true, "projects": [] }),
    )
    .await;
    // Deux globales de meme cle (une secrete pour alpha, une publique pour
    // bravo ; deux portees qui se recouvrent sont refusees a l'ecriture) :
    // chaque projet compte celle qui lui revient, avec son drapeau secret.
    create_global(
        &state,
        &admin,
        json!({ "key": "ZONE", "value": OTHER_SECRET, "secret": true,
                "environments": ["staging"], "all_projects": false,
                "projects": [a.to_string()] }),
    )
    .await;
    create_global(
        &state,
        &admin,
        json!({ "key": "ZONE", "value": "z", "secret": false,
                "environments": ["staging"], "all_projects": false,
                "projects": [b.to_string()] }),
    )
    .await;
    let path = |p: Uuid, env: &str| format!("/api/projects/{p}/variables/globals?env={env}");
    for role in ["developer", "ops", "admin"] {
        let s = login(&state, role).await;
        let r = send(&state, &s, "GET", &path(a, "staging"), None).await;
        assert_eq!(r.status, 200, "{role}: {}", r.raw);
        assert_eq!(
            r.json(),
            json!({ "environment": "staging", "variables": 3, "secrets": 2 }),
            "{role}"
        );
        assert_eq!(
            r.headers.get("cache-control").and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "{role}"
        );
        for leak in ["REGION", "TOKEN", "ZONE", "eu-west", SECRET, OTHER_SECRET] {
            assert!(!r.raw.contains(leak), "{role}: {}", r.raw);
        }
    }
    // Hors de la portee du secret ; nom que rien ne cible.
    let dev = login(&state, "developer").await;
    let r = send(&state, &dev, "GET", &path(b, "staging"), None).await;
    assert_eq!(
        r.json(),
        json!({ "environment": "staging", "variables": 2, "secrets": 0 })
    );
    let r = send(&state, &dev, "GET", &path(a, "qa"), None).await;
    assert_eq!(r.json()["variables"], 0);
    // Lecteur : 403 ; projet inconnu : 404 ; nom invalide : 422.
    let viewer = login(&state, "viewer").await;
    let r = send(&state, &viewer, "GET", &path(a, "staging"), None).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    let r = send(&state, &dev, "GET", &path(Uuid::new_v4(), "staging"), None).await;
    assert_eq!(r.status, 404, "{}", r.raw);
    let r = send(&state, &dev, "GET", &path(a, "Pas%20valide"), None).await;
    assert_eq!(r.status, 422, "{}", r.raw);
}

// --- arguments de build secrets (Compose C6) --------------------------------

const BUILD_SECRET: &str = "xxxxxxxx-build-secret-42";
const OTHER_BUILD_SECRET: &str = "xxxxxxxx-other-secret-42";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// Projet Compose `name` (depot public, aucun appel a GitHub) cree avec ses
/// variables (deux secrets) et ses confirmations ; renvoie (projet,
/// environnement).
async fn compose_project(state: &AppState, name: &str, confirmations: Value) -> (Uuid, Uuid) {
    let dev = login(state, "developer").await;
    let r = send(
        state,
        &dev,
        "POST",
        "/api/projects",
        Some(json!({
            "name": name,
            "source": { "type": "git", "repository": format!("example-org/app-a-{name}"), "branch": "main" },
            "build": { "kind": "compose", "path": "compose.yaml", "service": "web" },
            "variables": [
                { "key": "NEXT_PUBLIC_SITE_URL", "value": "https://app_a.example.com", "secret": false },
                { "key": "SENTRY_TOKEN", "value": BUILD_SECRET, "secret": true },
                { "key": "OTHER_SECRET", "value": OTHER_BUILD_SECRET, "secret": true },
            ],
            "build_arg_confirmations": confirmations,
        })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let p = r.json();
    (
        Uuid::parse_str(p["id"].as_str().unwrap()).unwrap(),
        Uuid::parse_str(p["environments"][0]["id"].as_str().unwrap()).unwrap(),
    )
}

/// Build envoye a l'agent pour un push du commit ; le deploiement est
/// ensuite marque en echec pour liberer l'environnement.
async fn compose_build(
    state: &AppState,
    agent: &mut Agent,
    project: Uuid,
    environment: Uuid,
) -> proto::BuildSpec {
    jobs::enqueue(
        &state.db,
        JobKind::Deploy,
        json!({ "project_id": project, "environment_id": environment, "commit_sha": COMMIT }),
        None,
    )
    .await
    .unwrap();
    run_jobs(state).await;
    let spec = agent
        .orders()
        .into_iter()
        .find_map(|o| match o {
            ControlToAgent::Build(spec) => Some(spec),
            _ => None,
        })
        .expect("ordre Build");
    let id = spec.deployment_id.0;
    agent
        .progress(state, id, Stage::Image, StageStatus::Started)
        .await;
    agent
        .progress(
            state,
            id,
            Stage::Image,
            StageStatus::Failed {
                message: "fin du test".into(),
            },
        )
        .await;
    run_jobs(state).await;
    agent.orders();
    spec
}

fn build_var<'a>(spec: &'a proto::BuildSpec, key: &str) -> &'a proto::BuildVar {
    spec.build_args
        .as_ref()
        .expect("variables des arguments de build")
        .vars
        .iter()
        .find(|v| v.key == key)
        .unwrap_or_else(|| panic!("{key} absente"))
}

fn confirmed(spec: &proto::BuildSpec) -> Vec<(String, String)> {
    spec.build_args
        .as_ref()
        .expect("variables des arguments de build")
        .confirmed
        .iter()
        .map(|c| (c.arg.clone(), c.variable.clone()))
        .collect()
}

fn pair(arg: &str, variable: &str) -> (String, String) {
    (arg.to_string(), variable.to_string())
}

#[tokio::test]
async fn secret_build_args_need_a_confirmation_by_a_variable_writer() {
    let (state, _pg) = common::state().await;
    let mut agent = attach_agent(&state).await;
    let (project, environment) = compose_project(&state, "stack", json!([])).await;
    let path = |arg: &str, var: &str| {
        format!("/api/projects/{project}/build-args/{arg}/{var}?env=production")
    };
    let list_path = format!("/api/projects/{project}/build-args?env=production");

    // Sans confirmation : l'agent sait que les secrets existent, sans valeur.
    let spec = compose_build(&state, &mut agent, project, environment).await;
    assert!(confirmed(&spec).is_empty());
    let site = build_var(&spec, "NEXT_PUBLIC_SITE_URL");
    assert_eq!(
        (site.value.as_ref().map(|v| v.expose()), site.secret),
        (Some("https://app_a.example.com"), false)
    );
    for key in ["SENTRY_TOKEN", "OTHER_SECRET"] {
        let v = build_var(&spec, key);
        assert!(v.secret && v.value.is_none(), "{v:?}");
    }

    // Ops lit (200), mais ne confirme pas (403) ; le viewer ne lit pas.
    let viewer = login(&state, "viewer").await;
    assert_eq!(
        send(&state, &viewer, "GET", &list_path, None).await.status,
        403
    );
    let ops = login(&state, "ops").await;
    let r = send(&state, &ops, "GET", &list_path, None).await;
    assert_eq!((r.status, r.json()), (200, json!([])), "{}", r.raw);
    let r = send(
        &state,
        &ops,
        "PUT",
        &path("SENTRY_AUTH", "SENTRY_TOKEN"),
        None,
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    let r = send(
        &state,
        &ops,
        "DELETE",
        &path("SENTRY_AUTH", "SENTRY_TOKEN"),
        None,
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    // Sans jeton CSRF : refuse.
    let dev = login(&state, "developer").await;
    let r = call(
        &state,
        "PUT",
        &path("SENTRY_AUTH", "SENTRY_TOKEN"),
        Req {
            cookie: Some(&dev.0),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    // Noms d'argument ou de variable invalides ou reserves.
    for (arg, var) in [
        ("BUILDKIT_SYNTAX", "SENTRY_TOKEN"),
        ("HTTP_PROXY", "SENTRY_TOKEN"),
        ("a-b", "SENTRY_TOKEN"),
        ("1X", "SENTRY_TOKEN"),
        ("SENTRY_AUTH", "sentry_token"),
        ("SENTRY_AUTH", "A-B"),
    ] {
        let r = send(&state, &dev, "PUT", &path(arg, var), None).await;
        assert_eq!(r.status, 422, "{arg}/{var}: {}", r.raw);
    }

    // Le developpeur (droit d'ecriture des variables) confirme : qui et quand.
    let r = send(
        &state,
        &dev,
        "PUT",
        &path("SENTRY_AUTH", "SENTRY_TOKEN"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let rows = r.json();
    assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(rows[0]["arg"], "SENTRY_AUTH");
    assert_eq!(rows[0]["variable"], "SENTRY_TOKEN");
    assert_eq!(rows[0]["confirmed_by"], "Test");
    assert!(
        rows[0]["confirmed_at"]
            .as_str()
            .is_some_and(|t| t.contains('T'))
    );
    // Ops voit la confirmation.
    let r = send(&state, &ops, "GET", &list_path, None).await;
    assert_eq!(r.json()[0]["variable"], "SENTRY_TOKEN", "{}", r.raw);
    // Idempotent.
    let r = send(
        &state,
        &dev,
        "PUT",
        &path("SENTRY_AUTH", "SENTRY_TOKEN"),
        None,
    )
    .await;
    assert_eq!(r.json().as_array().unwrap().len(), 1);
    let audit: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_events WHERE action LIKE 'build_arg.%' ORDER BY at",
    )
    .fetch_all(&state.db)
    .await
    .unwrap();
    assert_eq!(
        audit,
        ["build_arg.confirm"],
        "une seule confirmation auditee"
    );

    // Confirme : seule la valeur du secret cite part, avec le couple.
    let spec = compose_build(&state, &mut agent, project, environment).await;
    assert_eq!(confirmed(&spec), [pair("SENTRY_AUTH", "SENTRY_TOKEN")]);
    let token = build_var(&spec, "SENTRY_TOKEN");
    assert_eq!(token.value.as_ref().map(|v| v.expose()), Some(BUILD_SECRET));
    let other = build_var(&spec, "OTHER_SECRET");
    assert!(other.secret && other.value.is_none(), "{other:?}");
    // ... sans passer par la base.
    let dump: String = sqlx::query_scalar(
        "SELECT coalesce(string_agg(t, ' '), '') FROM ( \
           SELECT row_to_json(d)::text AS t FROM deployments d \
           UNION ALL SELECT row_to_json(j)::text FROM jobs j \
           UNION ALL SELECT row_to_json(a)::text FROM audit_events a \
           UNION ALL SELECT row_to_json(b)::text FROM build_arg_confirmations b) x",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert!(!dump.contains(BUILD_SECRET) && !dump.contains(OTHER_BUILD_SECRET));

    // Retrait : de nouveau refuse cote agent.
    let r = send(
        &state,
        &dev,
        "DELETE",
        &path("SENTRY_AUTH", "SENTRY_TOKEN"),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let r = send(
        &state,
        &dev,
        "DELETE",
        &path("SENTRY_AUTH", "SENTRY_TOKEN"),
        None,
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
    let spec = compose_build(&state, &mut agent, project, environment).await;
    assert!(confirmed(&spec).is_empty());
    assert!(build_var(&spec, "SENTRY_TOKEN").value.is_none());
}

/// Une confirmation vaut pour son projet et son environnement seulement.
#[tokio::test]
async fn build_arg_confirmation_of_another_project_or_environment_does_not_count() {
    let (state, _pg) = common::state().await;
    let mut agent = attach_agent(&state).await;
    let (a, env_a) = compose_project(&state, "stack", json!([])).await;
    let (b, _) = compose_project(
        &state,
        "other",
        json!([{ "arg": "SENTRY_AUTH", "variable": "SENTRY_TOKEN" }]),
    )
    .await;
    let staging = Uuid::new_v4();
    sqlx::query("INSERT INTO environments (id, project_id, name) VALUES ($1, $2, 'staging')")
        .bind(staging)
        .bind(a)
        .execute(&state.db)
        .await
        .unwrap();
    let dev = login(&state, "developer").await;
    let r = send(
        &state,
        &dev,
        "PUT",
        &format!("/api/projects/{a}/build-args/SENTRY_AUTH/SENTRY_TOKEN?env=staging"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let r = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{b}/build-args?env=production"),
        None,
    )
    .await;
    assert_eq!(r.json().as_array().unwrap().len(), 1, "{}", r.raw);

    // Production de A : ni la confirmation de B, ni celle de staging.
    let r = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{a}/build-args?env=production"),
        None,
    )
    .await;
    assert_eq!(r.json(), json!([]), "{}", r.raw);
    let spec = compose_build(&state, &mut agent, a, env_a).await;
    assert!(confirmed(&spec).is_empty());
    assert!(build_var(&spec, "SENTRY_TOKEN").value.is_none());
}

#[tokio::test]
async fn build_arg_confirmations_at_creation() {
    let (state, _pg) = common::state().await;
    let mut agent = attach_agent(&state).await;
    let (project, environment) = compose_project(
        &state,
        "stack",
        json!([{ "arg": "SENTRY_AUTH", "variable": "SENTRY_TOKEN" }]),
    )
    .await;
    let spec = compose_build(&state, &mut agent, project, environment).await;
    assert_eq!(confirmed(&spec), [pair("SENTRY_AUTH", "SENTRY_TOKEN")]);
    assert!(build_var(&spec, "OTHER_SECRET").value.is_none());
    let dev = login(&state, "developer").await;
    let r = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{project}/build-args?env=production"),
        None,
    )
    .await;
    assert_eq!(r.json()[0]["arg"], "SENTRY_AUTH", "{}", r.raw);
    assert_eq!(r.json()[0]["variable"], "SENTRY_TOKEN", "{}", r.raw);
    // Nom reserve, couple en double ou nom invalide : la creation est refusee.
    let c = |arg: &str, variable: &str| json!({ "arg": arg, "variable": variable });
    for bad in [
        json!([c("BUILDKIT_SYNTAX", "SENTRY_TOKEN")]),
        json!([c("A", "SENTRY_TOKEN"), c("A", "SENTRY_TOKEN")]),
        json!([c("a-b", "SENTRY_TOKEN")]),
        json!([c("A", "token")]),
        json!(["A"]),
    ] {
        let r = send(
            &state,
            &dev,
            "POST",
            "/api/projects",
            Some(json!({
                "name": "bad",
                "source": { "type": "git", "repository": "example-org/app-a-bad", "branch": "main" },
                "build": { "kind": "compose", "path": "compose.yaml", "service": "web" },
                "build_arg_confirmations": bad,
            })),
        )
        .await;
        assert_eq!(r.status, 422, "{bad}: {}", r.raw);
    }
    // Deux variables pour un meme argument : accepte.
    let r = send(
        &state,
        &dev,
        "POST",
        "/api/projects",
        Some(json!({
            "name": "two",
            "source": { "type": "git", "repository": "example-org/app-a-two", "branch": "main" },
            "build": { "kind": "compose", "path": "compose.yaml", "service": "web" },
            "build_arg_confirmations": [c("A", "SENTRY_TOKEN"), c("A", "OTHER_SECRET")],
        })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    // Un projet qui ne se construit pas avec Compose ne recoit rien, et ne
    // peut rien confirmer.
    let (railpack, env2) = {
        let r = send(
            &state,
            &dev,
            "POST",
            "/api/projects",
            Some(json!({
                "name": "rp",
                "source": { "type": "git", "repository": "example-org/app-a-rp", "branch": "main" },
                "build": { "kind": "railpack" },
            })),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
        let p = r.json();
        (
            Uuid::parse_str(p["id"].as_str().unwrap()).unwrap(),
            Uuid::parse_str(p["environments"][0]["id"].as_str().unwrap()).unwrap(),
        )
    };
    let r = send(
        &state,
        &dev,
        "PUT",
        &format!("/api/projects/{railpack}/build-args/SENTRY_AUTH/SENTRY_TOKEN?env=production"),
        None,
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert!(r.raw.contains("Compose"), "{}", r.raw);
    let spec = compose_build(&state, &mut agent, railpack, env2).await;
    assert!(spec.build_args.is_none());
}

/// Seuls les secrets confirmes sont dechiffres pour le build : un secret
/// non confirme part sans valeur, meme vide ou illisible (l'agent le traite
/// comme renseigne et refuse toute branche qui le recopierait) ; un secret
/// confirme illisible fait echouer le deploiement avec un message clair.
#[tokio::test]
async fn only_confirmed_secrets_are_opened_for_the_build() {
    let (state, _pg) = common::state().await;
    let mut agent = attach_agent(&state).await;
    let (project, environment) = compose_project(&state, "stack", json!([])).await;
    let dev = login(&state, "developer").await;
    // Secret vide : variable publique vide, puis rendue secrete.
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "EMPTY_SECRET", "value": "", "secret": false }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let r = put_var(
        &state,
        &dev,
        project,
        json!({ "key": "EMPTY_SECRET", "secret": true }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    // Secret non confirme illisible.
    sqlx::query("UPDATE project_variables SET value_sealed = $1 WHERE key = 'OTHER_SECRET'")
        .bind(vec![0u8])
        .execute(&state.db)
        .await
        .unwrap();
    let spec = compose_build(&state, &mut agent, project, environment).await;
    for key in ["EMPTY_SECRET", "OTHER_SECRET", "SENTRY_TOKEN"] {
        let v = build_var(&spec, key);
        assert!(v.secret && v.value.is_none(), "{key}: {v:?}");
    }

    // Secret confirme illisible : echec explicite, aucun ordre de build.
    let r = send(
        &state,
        &dev,
        "PUT",
        &format!("/api/projects/{project}/build-args/SENTRY_AUTH/SENTRY_TOKEN?env=production"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    sqlx::query("UPDATE project_variables SET value_sealed = $1 WHERE key = 'SENTRY_TOKEN'")
        .bind(vec![0u8])
        .execute(&state.db)
        .await
        .unwrap();
    jobs::enqueue(
        &state.db,
        JobKind::Deploy,
        json!({ "project_id": project, "environment_id": environment, "commit_sha": COMMIT }),
        None,
    )
    .await
    .unwrap();
    run_jobs(&state).await;
    assert!(
        !agent
            .orders()
            .iter()
            .any(|o| matches!(o, ControlToAgent::Build(_)))
    );
    let error: Option<String> = sqlx::query_scalar(
        "SELECT error FROM deployments WHERE project_id = $1 AND status = 'failed' \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(project)
    .fetch_one(&state.db)
    .await
    .unwrap();
    let error = error.unwrap_or_default();
    assert!(
        error.contains("SENTRY_TOKEN") && error.contains("illisible"),
        "{error}"
    );
}
