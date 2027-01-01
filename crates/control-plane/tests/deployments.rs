//! Deploiements cote plan de controle : file et verrou par environnement,
//! annulation, rollback, retention, chien de garde et reconciliation
//! (Review Focus 2, 3 et 4). L'agent est simule : ses ordres sont lus sur
//! la file du registre, ses messages passes a `on_agent_message`.

mod common;

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::api::{Reply, Req, call};
use control_plane::auth::password;
use control_plane::domain::databases;
use control_plane::domain::deployments::{orchestrator, retention};
use control_plane::domain::environments::{self as envs, NewEnvironment};
use control_plane::domain::projects::services::{self, Action, Target};
use control_plane::jobs::{self, JobKind};
use control_plane::state::{AppState, Clock};
use proto::{
    AgentState, AgentToControl, BuildSource, ControlToAgent, DeploymentOutcome, LogLine, LogStream,
    LogTarget, RunningDeployment, Stage, StageStatus,
};
use rsa::pkcs1::EncodeRsaPrivateKey;
use serde_json::{Value, json};
use shared::config::Config;
use shared::ids::{DeploymentId, ProjectId, ServerId};
use tokio::sync::mpsc;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Mot de passe de test tire a l'execution (aucun secret dans le code).
static PASSWORD: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("essai-{}", Uuid::new_v4().simple()));
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const HEAD: &str = "89abcdef0123456789abcdef0123456789abcdef";
const INSTALLATION_TOKEN: &str = "ghs_DeployTokenNeverStored0042";

struct Env {
    state: AppState,
    _pg: common::TestDb,
    server: Uuid,
    agent: mpsc::Receiver<ControlToAgent>,
    offset: Arc<AtomicU64>,
    /// `RequestState` recus (retires de `orders`).
    state_requests: usize,
}

impl Env {
    async fn new() -> Self {
        let (mut state, pg) = common::state().await;
        let offset = Arc::new(AtomicU64::new(0));
        let o = offset.clone();
        state.clock = Clock::from_fn(move || {
            SystemTime::now() + Duration::from_secs(o.load(Ordering::SeqCst))
        });
        let server = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO servers (id, name, kind, cert_fingerprint) VALUES ($1, 'local', 'local', 'AA:BB')",
        )
        .bind(server)
        .execute(&state.db)
        .await
        .unwrap();
        let agent = state.agents.attach_channel(ServerId(server));
        Self {
            state,
            _pg: pg,
            server,
            agent,
            offset,
            state_requests: 0,
        }
    }

    fn advance_clock(&self, by: Duration) {
        self.offset.fetch_add(by.as_secs(), Ordering::SeqCst);
    }

    /// Ordres recus par l'agent depuis le dernier appel.
    fn orders(&mut self) -> Vec<ControlToAgent> {
        let mut out = Vec::new();
        while let Ok(m) = self.agent.try_recv() {
            // Demande d'etat apres un deploiement reussi : comptee a part.
            if matches!(m, ControlToAgent::RequestState) {
                self.state_requests += 1;
            } else {
                out.push(m);
            }
        }
        out
    }

    /// `RequestState` recus depuis le dernier appel.
    fn take_state_requests(&mut self) -> usize {
        self.orders();
        std::mem::take(&mut self.state_requests)
    }

    /// Execute toutes les taches en file (deploy et cleanup), comme le
    /// travailleur.
    async fn run_jobs(&self) {
        for _ in 0..100 {
            let Some(job) = jobs::claim(&self.state.db, &self.state.clock, "test")
                .await
                .unwrap()
            else {
                return;
            };
            let id = job.id;
            let result = match job.kind {
                JobKind::Deploy => orchestrator::handle_deploy(&self.state, job).await,
                JobKind::Cleanup => retention::handle_cleanup(&self.state, job).await,
                // Envoi teste dans tests/notifications.rs.
                JobKind::Notify => Ok(()),
                other => panic!("tache inattendue : {other}"),
            };
            match result {
                Ok(()) => {
                    jobs::complete(&self.state.db, &self.state.clock, id, "test")
                        .await
                        .unwrap();
                }
                Err(e) => {
                    jobs::fail(
                        &self.state.db,
                        &self.state.clock,
                        id,
                        "test",
                        &e.message,
                        jobs::Failure::Terminal,
                    )
                    .await
                    .unwrap();
                }
            }
        }
        panic!("file de taches sans fin");
    }

    async fn agent_says(&self, msg: AgentToControl) {
        orchestrator::on_agent_message(&self.state, ServerId(self.server), msg).await;
    }

    async fn progress(&self, id: Uuid, stage: Stage, status: StageStatus) {
        self.agent_says(AgentToControl::DeployProgress {
            deployment_id: DeploymentId(id),
            stage,
            status,
        })
        .await;
    }

    async fn build_ok(&self, id: Uuid) {
        self.progress(id, Stage::Image, StageStatus::Started).await;
        self.progress(id, Stage::Image, StageStatus::Succeeded)
            .await;
    }

    async fn deploy_ok(&self, id: Uuid) {
        for stage in [Stage::Start, Stage::Healthcheck, Stage::Switch] {
            self.progress(id, stage, StageStatus::Started).await;
            self.progress(id, stage, StageStatus::Succeeded).await;
        }
    }

    async fn get(&self, id: Uuid) -> Value {
        let r = sqlx::query_scalar::<_, String>("SELECT status FROM deployments WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.state.db)
            .await
            .unwrap();
        assert!(r.is_some(), "deploiement {id} absent");
        let admin = login(&self.state, "viewer").await;
        let reply = send(
            &self.state,
            &admin,
            "GET",
            &format!("/api/deployments/{id}"),
            None,
        )
        .await;
        assert_eq!(reply.status, 200, "{}", reply.raw);
        reply.json()
    }

    async fn status(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM deployments WHERE id = $1")
            .bind(id)
            .fetch_one(&self.state.db)
            .await
            .unwrap()
    }
}

async fn login(state: &AppState, role: &str) -> (String, String) {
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
    session: &(String, String),
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Reply {
    call(
        state,
        method,
        path,
        Req {
            cookie: Some(&session.0),
            csrf: Some(&session.1),
            body,
            ..Req::default()
        },
    )
    .await
}

/// Projet cree par l'API ; renvoie (projet, environnement production).
async fn project(state: &AppState, body: Value) -> (Uuid, Uuid) {
    let dev = login(state, "developer").await;
    let r = send(state, &dev, "POST", "/api/projects", Some(body)).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let p = r.json();
    let id = Uuid::parse_str(p["id"].as_str().unwrap()).unwrap();
    let env = Uuid::parse_str(p["environments"][0]["id"].as_str().unwrap()).unwrap();
    (id, env)
}

async fn image_project(state: &AppState, name: &str) -> (Uuid, Uuid) {
    project(
        state,
        json!({ "name": name, "source": { "type": "image", "image": "ghcr.io/acme/app:1" } }),
    )
    .await
}

/// Deploiement manuel par l'API (developer) ; renvoie son identifiant.
async fn deploy(state: &AppState, project: Uuid) -> Uuid {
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
    assert_eq!(r.json()["status"], "queued");
    assert_eq!(r.json()["trigger"], "manual");
    Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap()
}

fn builds(orders: &[ControlToAgent]) -> Vec<Uuid> {
    orders
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::Build(spec) => Some(spec.deployment_id.0),
            _ => None,
        })
        .collect()
}

fn deploys(orders: &[ControlToAgent]) -> Vec<Uuid> {
    orders
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::Deploy(spec) => Some(spec.deployment_id.0),
            _ => None,
        })
        .collect()
}

/// Deploiements vises par `RemoveDeployment`, chacun une fois (l'ordre est
/// renvoye par chaque tache `cleanup` tant que l'agent ne l'a pas accuse).
fn removals(orders: &[ControlToAgent]) -> Vec<Uuid> {
    let mut out: Vec<Uuid> = Vec::new();
    for o in orders {
        if let ControlToAgent::RemoveDeployment { deployment_id } = o
            && !out.contains(&deployment_id.0)
        {
            out.push(deployment_id.0);
        }
    }
    out
}

fn stops(orders: &[ControlToAgent]) -> Vec<Uuid> {
    orders
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::Stop { deployment_id } => Some(deployment_id.0),
            _ => None,
        })
        .collect()
}

/// Deploiement complet et reussi ; renvoie son identifiant.
async fn successful_deploy(env: &mut Env, project: Uuid) -> Uuid {
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    env.build_ok(id).await;
    let orders = env.orders();
    assert!(
        matches!(orders.first(), Some(ControlToAgent::ApplyRoutes(_))),
        "table des routes avant Deploy : {orders:?}"
    );
    assert_eq!(deploys(&orders), vec![id]);
    env.deploy_ok(id).await;
    assert_eq!(env.status(id).await, "success");
    id
}

/// Secret fixe pour tous les projets (test du message d'erreur).
struct FixedSecret(&'static str);

impl control_plane::domain::logs::redact::SecretValues for FixedSecret {
    fn values(
        &self,
        _project: Uuid,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = control_plane::domain::logs::redact::SecretsResult>
                + Send
                + '_,
        >,
    > {
        let v = zeroize::Zeroizing::new(self.0.to_string());
        Box::pin(async move { Ok(vec![v]) })
    }
}

#[tokio::test]
async fn deployment_error_message_redacted() {
    const SECRET: &str = "sk-live-0123456789abcdef";
    let mut env = Env::new().await;
    env.state.logs = control_plane::domain::logs::hub::LogHub::new(
        env.state.agents.clone(),
        Arc::new(FixedSecret(SECRET)),
    );
    let (p, _) = image_project(&env.state, "web").await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.orders();
    env.progress(id, Stage::Image, StageStatus::Started).await;
    env.progress(
        id,
        Stage::Image,
        StageStatus::Failed {
            message: format!("connexion refusee : token={SECRET}"),
        },
    )
    .await;
    let d = env.get(id).await;
    assert_eq!(d["status"], "failed");
    let error = d["error"].as_str().unwrap();
    assert!(!error.contains(SECRET), "{error}");
    assert!(error.contains("••••"), "{error}");
    let steps = d["steps"].as_array().unwrap();
    let step = steps.iter().find(|s| s["stage"] == "image").unwrap();
    assert!(!step.to_string().contains(SECRET), "{step}");
}

/// Plusieurs secrets fixes pour tous les projets.
struct FixedSecrets(&'static [&'static str]);

impl control_plane::domain::logs::redact::SecretValues for FixedSecrets {
    fn values(
        &self,
        _project: Uuid,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = control_plane::domain::logs::redact::SecretsResult>
                + Send
                + '_,
        >,
    > {
        let v: Vec<_> = self
            .0
            .iter()
            .map(|s| zeroize::Zeroizing::new((*s).to_string()))
            .collect();
        Box::pin(async move { Ok(v) })
    }
}

/// Cause d'un echec d'outil telle que l'agent l'envoie (derniere ligne de la
/// sortie d'erreur, intacte : ni `;` remplace, ni coupe a 128 octets) pour
/// un secret du projet ABSENT de l'environnement de la commande (etape
/// `config`, `buildctl`, `git` : l'agent ne peut pas le retirer). Le plan de
/// controle le masque en entier, puis coupe a la longueur d'affichage, dans
/// la cause du deploiement et dans le message de l'etape :
/// - secret qui contient `;` ;
/// - secret a cheval sur l'ancienne borne de l'agent (128 octets) ;
/// - secret a cheval sur la coupe du plan de controle (512 caracteres).
#[tokio::test]
async fn tool_failure_cause_secret_outside_command_env_redacted() {
    const WITH_SEMICOLON: &str = "Xy;9-k2mq-77fa";
    const AT_OLD_BOUND: &str = "Qm7-zz81-k0pw-4410";
    const AT_DISPLAY_CUT: &str = "Lr5-tt62-v9xc-0077";
    const SECRETS: &[&str] = &[WITH_SEMICOLON, AT_OLD_BOUND, AT_DISPLAY_CUT];
    let mut env = Env::new().await;
    env.state.logs = control_plane::domain::logs::hub::LogHub::new(
        env.state.agents.clone(),
        Arc::new(FixedSecrets(SECRETS)),
    );
    let head = "docker compose config : echec (exit status: 1) : ";
    let cases = [
        (
            "web",
            WITH_SEMICOLON,
            format!("{head}invalid interpolation format for DB_PASSWORD: \"{WITH_SEMICOLON}\""),
        ),
        (
            "api",
            AT_OLD_BOUND,
            // Le secret commence avant l'octet 128 et finit apres.
            format!("{head}{}{AT_OLD_BOUND} fin", "a".repeat(120 - head.len())),
        ),
        (
            "app",
            AT_DISPLAY_CUT,
            format!("{head}{}{AT_DISPLAY_CUT} fin", "b".repeat(505 - head.len())),
        ),
    ];
    for (name, secret, message) in cases {
        let (p, _) = image_project(&env.state, name).await;
        let id = deploy(&env.state, p).await;
        env.run_jobs().await;
        env.orders();
        env.progress(id, Stage::Image, StageStatus::Started).await;
        env.progress(id, Stage::Image, StageStatus::Failed { message })
            .await;
        let d = env.get(id).await;
        assert_eq!(d["status"], "failed");
        let error = d["error"].as_str().unwrap();
        // Ni la valeur, ni un morceau de 4 caracteres (debut).
        assert!(!error.contains(&secret[..4]), "{name} : {error}");
        assert!(error.starts_with(head), "{name} : {error}");
        assert!(error.chars().count() <= 513, "{name}");
        let steps = d["steps"].as_array().unwrap();
        let step = steps.iter().find(|s| s["stage"] == "image").unwrap();
        let step_message = step["message"].as_str().unwrap();
        assert!(
            !step_message.contains(&secret[..4]),
            "{name} : {step_message}"
        );
    }
}

#[tokio::test]
async fn failed_healthcheck_keeps_old_serving_and_marks_failed() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let v1 = successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    assert!(env.orders().is_empty(), "v1 conservee, rien a nettoyer");

    let v2 = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![v2]);
    env.build_ok(v2).await;
    assert_eq!(deploys(&env.orders()), vec![v2]);
    env.progress(v2, Stage::Start, StageStatus::Started).await;
    env.progress(v2, Stage::Start, StageStatus::Succeeded).await;
    env.progress(v2, Stage::Healthcheck, StageStatus::Started)
        .await;
    env.progress(
        v2,
        Stage::Healthcheck,
        StageStatus::Failed {
            message: "healthcheck GET / : 5 essais sans reponse".into(),
        },
    )
    .await;

    let d2 = env.get(v2).await;
    assert_eq!(d2["status"], "failed");
    assert!(d2["error"].as_str().unwrap().contains("healthcheck"));
    assert_eq!(d2["current"], false);
    assert_eq!(d2["stage"], "healthcheck");
    let steps = d2["steps"].as_array().unwrap();
    let hc = steps.iter().find(|s| s["stage"] == "healthcheck").unwrap();
    assert_eq!(hc["status"], "failed");
    assert!(
        !steps.iter().any(|s| s["stage"] == "switch"),
        "pas de bascule"
    );
    let d1 = env.get(v1).await;
    assert_eq!(d1["status"], "success");
    assert_eq!(d1["current"], true, "l'ancien sert toujours");

    // Un message rejoue ne change rien (premier statut terminal).
    env.progress(v2, Stage::Switch, StageStatus::Succeeded)
        .await;
    assert_eq!(env.status(v2).await, "failed");

    env.run_jobs().await;
    let orders = env.orders();
    assert_eq!(removals(&orders), vec![v2], "seul le nouveau est retire");
    assert!(stops(&orders).is_empty());
    assert!(deploys(&orders).is_empty() && builds(&orders).is_empty());
}

#[tokio::test]
async fn second_deploy_same_env_waits_queued() {
    let mut env = Env::new().await;
    let (p, environment) = image_project(&env.state, "web").await;
    let first = deploy(&env.state, p).await;
    let second = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![first], "un seul build part");
    assert_eq!(env.status(first).await, "running");
    assert_eq!(env.status(second).await, "queued");

    // Avancements concurrents : toujours un seul en cours.
    let (a, b) = tokio::join!(
        orchestrator::advance(&env.state, environment),
        orchestrator::advance(&env.state, environment)
    );
    a.unwrap();
    b.unwrap();
    assert!(env.orders().is_empty());
    let running: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM deployments WHERE environment_id = $1 AND status = 'running'",
    )
    .bind(environment)
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    assert_eq!(running, 1);
    // Garantie de la base elle-meme.
    let forced = sqlx::query("UPDATE deployments SET status = 'running' WHERE id = $1")
        .bind(second)
        .execute(&env.state.db)
        .await;
    assert!(
        forced.is_err(),
        "deux deploiements en cours refuses par la base"
    );

    env.build_ok(first).await;
    env.orders();
    env.deploy_ok(first).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![second]);
    assert_eq!(env.status(second).await, "running");
}

#[tokio::test]
async fn cancel_during_build_cleans_up() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let dev = login(&env.state, "developer").await;
    let first = deploy(&env.state, p).await;
    let second = deploy(&env.state, p).await;
    let third = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![first]);
    env.progress(first, Stage::Image, StageStatus::Started)
        .await;

    // En file : annule tout de suite, sans ordre a l'agent.
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{third}/cancel"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["status"], "cancelled");
    assert!(env.orders().is_empty());

    // En cours : `Stop`, puis confirmation de l'agent.
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{first}/cancel"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["status"], "running");
    assert_eq!(r.json()["cancel_requested"], true);
    assert_eq!(stops(&env.orders()), vec![first]);
    env.progress(first, Stage::Image, StageStatus::Cancelled)
        .await;
    let d = env.get(first).await;
    assert_eq!(d["status"], "cancelled");
    assert_eq!(d["steps"][0]["status"], "cancelled");

    // Nettoyage (build et conteneur) et deploiement suivant.
    env.run_jobs().await;
    let orders = env.orders();
    assert_eq!(removals(&orders), vec![first]);
    assert_eq!(builds(&orders), vec![second]);

    // Annulation qui croise un `Failed` de l'agent : annule.
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{second}/cancel"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(stops(&env.orders()), vec![second]);
    env.progress(
        second,
        Stage::Image,
        StageStatus::Failed {
            message: "interrompu".into(),
        },
    )
    .await;
    assert_eq!(env.status(second).await, "failed");
    env.progress(second, Stage::Image, StageStatus::Cancelled)
        .await;
    assert_eq!(env.status(second).await, "cancelled");

    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{second}/cancel"),
        None,
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "already_finished");
}

#[tokio::test]
async fn cancel_requested_when_build_already_finished_is_cancelled() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let dev = login(&env.state, "developer").await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.orders();
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{id}/cancel"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    env.orders();
    // Le build se termine avant le `Stop` : aucun `Deploy`.
    env.build_ok(id).await;
    assert!(deploys(&env.orders()).is_empty());
    assert_eq!(env.status(id).await, "cancelled");
}

#[tokio::test]
async fn rollback_uses_retained_image_without_rebuild() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let dev = login(&env.state, "developer").await;
    let v1 = successful_deploy(&mut env, p).await;
    let v2 = successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    env.orders();
    let image_v1 = env.get(v1).await["image"].as_str().unwrap().to_string();
    assert_eq!(image_v1, format!("ciphera.invalid/web-production:{v1}"));

    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{v1}/rollback"),
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let back = r.json();
    assert_eq!(back["trigger"], "rollback");
    assert_eq!(back["status"], "queued");
    assert_eq!(back["rollback_of"], v1.to_string());
    assert_eq!(back["image"], image_v1);
    let rb = Uuid::parse_str(back["id"].as_str().unwrap()).unwrap();

    env.run_jobs().await;
    let orders = env.orders();
    assert!(builds(&orders).is_empty(), "aucun build : {orders:?}");
    let spec = orders
        .iter()
        .find_map(|o| match o {
            ControlToAgent::Deploy(spec) => Some(spec.clone()),
            _ => None,
        })
        .expect("Deploy du rollback");
    assert_eq!(spec.deployment_id.0, rb);
    assert_eq!(spec.image.0, image_v1);
    assert!(spec.compose.is_none());
    // Nom du service : alias `web.internal` sur le reseau du projet.
    assert_eq!(spec.service_name.as_deref(), Some("web"));
    env.deploy_ok(rb).await;
    let d = env.get(rb).await;
    assert_eq!(d["status"], "success");
    assert_eq!(d["current"], true);
    assert_eq!(env.get(v2).await["current"], false);

    // Un deploiement en echec n'a pas d'image conservee.
    let bad = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.progress(
        bad,
        Stage::Image,
        StageStatus::Failed {
            message: "pull refuse".into(),
        },
    )
    .await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{bad}/rollback"),
        None,
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "not_rollbackable");
}

#[tokio::test]
async fn compose_rollback_redeploys_the_whole_bundle() {
    let mut env = Env::new().await;
    let (p, environment) = project(
        &env.state,
        json!({
            "name": "stack",
            "source": { "type": "git", "repository": "acme/stack", "branch": "main" },
            "build": { "kind": "compose", "path": "compose.yaml", "service": "web" }
        }),
    )
    .await;
    // Push (commit connu, depot public : aucun appel a GitHub).
    jobs::enqueue(
        &env.state.db,
        JobKind::Deploy,
        json!({ "project_id": p, "environment_id": environment, "commit_sha": COMMIT }),
        None,
    )
    .await
    .unwrap();
    env.run_jobs().await;
    let orders = env.orders();
    let ControlToAgent::Build(spec) = &orders[0] else {
        panic!("Build attendu : {orders:?}");
    };
    let v1 = spec.deployment_id.0;
    assert!(matches!(
        &spec.build,
        proto::BuildMethod::Compose { path, service } if path == "compose.yaml" && service == "web"
    ));
    assert!(spec.git_token.is_none(), "pas d'App : depot public");
    env.build_ok(v1).await;
    let orders = env.orders();
    let first = orders
        .iter()
        .find_map(|o| match o {
            ControlToAgent::Deploy(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap();
    let compose = first.compose.expect("deploiement Compose");
    assert_eq!(compose.service, "web");
    assert_eq!(compose.bundle.0, v1);
    env.deploy_ok(v1).await;
    let push = env.get(v1).await;
    assert_eq!(push["trigger"], "push");
    assert_eq!(push["commit_sha"], COMMIT);
    assert_eq!(push["branch"], "main");

    let dev = login(&env.state, "developer").await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{v1}/rollback"),
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let rb = Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap();
    env.run_jobs().await;
    let orders = env.orders();
    assert!(builds(&orders).is_empty());
    let spec = orders
        .iter()
        .find_map(|o| match o {
            ControlToAgent::Deploy(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(spec.deployment_id.0, rb);
    let compose = spec.compose.unwrap();
    assert_eq!(
        compose.bundle.0, v1,
        "ensemble Compose du deploiement d'origine"
    );
    assert_eq!(compose.service, "web");
}

#[tokio::test]
async fn retention_keeps_last_5() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let mut ids = Vec::new();
    let mut removed = Vec::new();
    for _ in 0..7 {
        ids.push(successful_deploy(&mut env, p).await);
        env.run_jobs().await;
        let sent = removals(&env.orders());
        // Accuse de l'agent : sans lui, l'ordre repartirait a chaque tache.
        for id in &sent {
            env.agent_says(AgentToControl::DeploymentRemoved {
                deployment_id: DeploymentId(*id),
            })
            .await;
        }
        removed.extend(sent);
    }
    assert_eq!(removed, vec![ids[0], ids[1]], "les deux plus anciens");
    assert_eq!(env.get(ids[0]).await["can_rollback"], false);
    assert_eq!(env.get(ids[2]).await["can_rollback"], true);
    let dev = login(&env.state, "developer").await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{}/rollback", ids[0]),
        None,
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);

    // Un rollback vers le plus ancien conserve protege son image, meme
    // quand il sort lui-meme des 5 derniers.
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{}/rollback", ids[2]),
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let rb = Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap();
    env.run_jobs().await;
    env.orders();
    env.deploy_ok(rb).await;
    env.run_jobs().await;
    // Conserves : rb, ids[6..2] -> ids[2] sort des 5 mais reste (image de rb).
    assert_eq!(removals(&env.orders()), Vec::<Uuid>::new());
    assert_eq!(env.get(ids[2]).await["can_rollback"], true);
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM deployments WHERE cleaned_at IS NULL AND status = 'success'",
    )
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    assert_eq!(kept, 6, "5 deploiements conserves + l'image du rollback");
}

#[tokio::test]
async fn agent_disconnect_marks_failed_after_10min() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let first = deploy(&env.state, p).await;
    let second = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![first]);

    // Des lignes de journal sont des nouvelles.
    env.advance_clock(Duration::from_secs(9 * 60));
    env.agent_says(AgentToControl::LogLine(LogLine {
        target: LogTarget::Deployment(DeploymentId(first)),
        stream: LogStream::Stdout,
        timestamp_ms: 0,
        line: "#4 pnpm install".into(),
    }))
    .await;
    env.advance_clock(Duration::from_secs(2 * 60));
    assert_eq!(orchestrator::sweep_stale(&env.state).await.unwrap(), 0);
    assert_eq!(env.status(first).await, "running");

    // L'agent se tait (deconnexion) : 10 min plus tard, echec.
    env.state.agents.disconnect(ServerId(env.server));
    env.advance_clock(Duration::from_secs(7 * 60));
    assert_eq!(orchestrator::sweep_stale(&env.state).await.unwrap(), 0);
    env.advance_clock(Duration::from_secs(2 * 60));
    assert_eq!(orchestrator::sweep_stale(&env.state).await.unwrap(), 1);
    let d = env.get(first).await;
    assert_eq!(d["status"], "failed");
    assert!(d["error"].as_str().unwrap().contains("10 minutes"));

    // L'environnement est libere : le suivant demarre, agent toujours absent.
    env.run_jobs().await;
    assert_eq!(env.status(second).await, "running");
    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    assert!(env.orders().is_empty(), "rien n'a pu partir");
    // A la reconnexion : l'issue reelle du premier (servi) prime sur l'echec
    // presume, le second (jamais recu) est envoye, la table des routes suit.
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![RunningDeployment {
            deployment_id: DeploymentId(first),
            service_id: shared::ids::ServiceId::new(),
            image: proto::ImageRef("x".into()),
            healthy: true,
            serving: true,
            runs_as_root: false,
        }],
        in_progress: vec![],
        outcomes: vec![DeploymentOutcome {
            deployment_id: DeploymentId(first),
            stage: Stage::Switch,
            status: StageStatus::Succeeded,
        }],
    }))
    .await;
    assert_eq!(env.status(first).await, "success");
    let orders = env.orders();
    assert_eq!(builds(&orders), vec![second]);
    assert!(matches!(
        orders.last(),
        Some(ControlToAgent::ApplyRoutes(_))
    ));
}

#[tokio::test]
async fn reconcile_on_reconnect_updates_status() {
    let mut env = Env::new().await;
    let (a, _) = image_project(&env.state, "alpha").await;
    let (b, _) = image_project(&env.state, "bravo").await;
    let (c, _) = image_project(&env.state, "charlie").await;
    let (d, _) = image_project(&env.state, "delta").await;
    let da = deploy(&env.state, a).await;
    let db = deploy(&env.state, b).await;
    let dc = deploy(&env.state, c).await;
    env.run_jobs().await;
    env.build_ok(da).await;
    env.orders();
    // Ordres envoyes il y a plus de 30 s.
    env.advance_clock(Duration::from_secs(60));
    // Agent coupe juste apres la demande (D7 : refusee hors ligne) : le
    // deploiement de delta ne part pas.
    let dd = deploy(&env.state, d).await;
    env.state.agents.disconnect(ServerId(env.server));
    env.run_jobs().await;
    assert_eq!(env.status(dd).await, "running");

    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![],
        in_progress: vec![DeploymentId(db)],
        outcomes: vec![DeploymentOutcome {
            deployment_id: DeploymentId(da),
            stage: Stage::Switch,
            status: StageStatus::Succeeded,
        }],
    }))
    .await;
    assert_eq!(env.status(da).await, "success", "issue gardee appliquee");
    assert_eq!(env.status(db).await, "running", "en cours : on attend");
    let lost = env.get(dc).await;
    assert_eq!(lost["status"], "failed", "perdu");
    assert!(lost["error"].as_str().unwrap().contains("perdu"));
    let orders = env.orders();
    assert_eq!(removals(&orders), vec![dc]);
    assert_eq!(builds(&orders), vec![dd], "envoye a la reconnexion");
    assert!(
        matches!(orders.last(), Some(ControlToAgent::ApplyRoutes(_))),
        "table des routes apres chaque reconnexion : {orders:?}"
    );

    // `State` rejoue : idempotent.
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![],
        in_progress: vec![DeploymentId(db), DeploymentId(dd)],
        outcomes: vec![DeploymentOutcome {
            deployment_id: DeploymentId(da),
            stage: Stage::Switch,
            status: StageStatus::Succeeded,
        }],
    }))
    .await;
    assert_eq!(env.status(da).await, "success");
    assert_eq!(env.status(dc).await, "failed");
    let orders = env.orders();
    assert!(builds(&orders).is_empty() && removals(&orders).is_empty());

    // Un autre serveur ne peut pas toucher a ces deploiements.
    orchestrator::on_agent_message(
        &env.state,
        ServerId::new(),
        AgentToControl::DeployProgress {
            deployment_id: DeploymentId(db),
            stage: Stage::Image,
            status: StageStatus::Failed {
                message: "x".into(),
            },
        },
    )
    .await;
    assert_eq!(env.status(db).await, "running");
}

#[tokio::test]
async fn viewer_cannot_deploy_403() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let ok = successful_deploy(&mut env, p).await;
    let viewer = login(&env.state, "viewer").await;
    let create = send(
        &env.state,
        &viewer,
        "POST",
        &format!("/api/projects/{p}/deployments"),
        None,
    )
    .await;
    assert_eq!(create.status, 403, "{}", create.raw);
    for action in ["cancel", "rollback"] {
        let r = send(
            &env.state,
            &viewer,
            "POST",
            &format!("/api/deployments/{ok}/{action}"),
            None,
        )
        .await;
        assert_eq!(r.status, 403, "{action} : {}", r.raw);
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM deployments")
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    assert_eq!(count, 1, "rien de cree");
    assert_eq!(
        send(&env.state, &viewer, "GET", "/api/deployments", None)
            .await
            .status,
        200
    );
    assert_eq!(
        send(
            &env.state,
            &viewer,
            "GET",
            &format!("/api/deployments/{ok}"),
            None
        )
        .await
        .status,
        200
    );
    // Sans jeton CSRF : refuse meme pour un developer.
    let dev = login(&env.state, "developer").await;
    let r = call(
        &env.state,
        "POST",
        &format!("/api/projects/{p}/deployments"),
        Req {
            cookie: Some(&dev.0),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    let unauth = call(&env.state, "GET", "/api/deployments", Req::default()).await;
    assert_eq!(unauth.status, 401);
}

#[tokio::test]
async fn list_filters_and_unknown_targets() {
    let mut env = Env::new().await;
    let (a, _) = image_project(&env.state, "alpha").await;
    let (b, _) = image_project(&env.state, "bravo").await;
    let ok = successful_deploy(&mut env, a).await;
    let queued = deploy(&env.state, b).await;
    let viewer = login(&env.state, "viewer").await;
    let list = |q: String| {
        let state = env.state.clone();
        let viewer = viewer.clone();
        async move {
            send(
                &state,
                &viewer,
                "GET",
                &format!("/api/deployments{q}"),
                None,
            )
            .await
        }
    };
    let all = list(String::new()).await.json();
    assert_eq!(all.as_array().unwrap().len(), 2);
    assert_eq!(all[0]["id"], queued.to_string(), "plus recent d'abord");
    assert_eq!(
        all[1]["number"].as_i64().unwrap() + 1,
        all[0]["number"].as_i64().unwrap()
    );
    let by_project = list(format!("?project={a}")).await.json();
    assert_eq!(by_project.as_array().unwrap().len(), 1);
    assert_eq!(by_project[0]["id"], ok.to_string());
    assert_eq!(by_project[0]["project_name"], "alpha");
    assert_eq!(by_project[0]["environment"], "production");
    let steps: Vec<&str> = by_project[0]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stage"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["image", "start", "healthcheck", "switch"]);
    assert!(by_project[0]["duration_ms"].as_i64().is_some());
    let q = list("?status=queued".into()).await.json();
    assert_eq!(q.as_array().unwrap().len(), 1);
    assert_eq!(q[0]["id"], queued.to_string());
    assert_eq!(list("?status=bogus".into()).await.status, 422);
    assert_eq!(list("?project=pas-un-uuid".into()).await.status, 422);
    assert_eq!(list("?limit=0".into()).await.status, 422);
    let missing = send(
        &env.state,
        &viewer,
        "GET",
        &format!("/api/deployments/{}", Uuid::new_v4()),
        None,
    )
    .await;
    assert_eq!(missing.status, 404);
    let dev = login(&env.state, "developer").await;
    let no_env = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{a}/deployments"),
        Some(json!({ "environment": "staging" })),
    )
    .await;
    assert_eq!(no_env.status, 404, "{}", no_env.raw);
    let no_project = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{}/deployments", Uuid::new_v4()),
        None,
    )
    .await;
    assert_eq!(no_project.status, 404, "{}", no_project.raw);
}

#[tokio::test]
async fn project_delete_removes_agent_resources() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let v1 = successful_deploy(&mut env, p).await;
    let v2 = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.orders();
    let admin = login(&env.state, "admin").await;
    let r = send(
        &env.state,
        &admin,
        "DELETE",
        &format!("/api/projects/{p}"),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let removed: HashSet<Uuid> = removals(&env.orders()).into_iter().collect();
    assert_eq!(removed, HashSet::from([v1, v2]));
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM deployments")
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// Cle RSA 2048 jetable de la GitHub App simulee (PKCS#1 PEM).
fn test_key() -> &'static String {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut rng = rand::rand_core::UnwrapErr(rand::rngs::SysRng);
        let key = rsa::PrivateKey::new(&mut rng, 2048).unwrap();
        let der = key.to_pkcs1_der().unwrap();
        let body = STANDARD.encode(der.as_bytes());
        // En-tete PEM factice coupe par concat! : aucune ligne de la source n'imite une vraie cle (scanner de secrets).
        let mut pem = String::from(concat!("-----BEGIN RSA ", "PRIVATE KEY-----\n"));
        for line in body.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(line).unwrap());
            pem.push('\n');
        }
        pem.push_str("-----END RSA PRIVATE KEY-----\n");
        pem
    })
}

/// GitHub simule : App enregistree, installation 42 sur `acme/web`, jeton
/// d'installation, depot d'id 777 et tete de `main`.
async fn github_mock(env: &mut Env) -> MockServer {
    let server = MockServer::start().await;
    let uri = server.uri();
    env.state.cfg = Arc::new(
        Config::from_lookup(|name| match name {
            "CIPHERA_DATABASE_URL" => Some("postgres://u:p@127.0.0.1/c".to_string()),
            "CIPHERA_GITHUB_API_URL" => Some(uri.clone()),
            _ => None,
        })
        .unwrap(),
    );
    sqlx::query(
        "INSERT INTO github_app (app_id, slug, name, owner_login, html_url, \
         private_key_sealed, webhook_secret_sealed) \
         VALUES (123, 'ciphera-ab12cd', 'Ciphera ab12cd', 'acme', \
         'https://github.com/apps/ciphera-ab12cd', $1, $2)",
    )
    .bind(
        env.state
            .secrets
            .seal_bound(
                control_plane::secrets::labels::GITHUB_PRIVATE_KEY,
                test_key().as_bytes(),
            )
            .unwrap(),
    )
    .bind(
        env.state
            .secrets
            .seal_bound(
                control_plane::secrets::labels::GITHUB_WEBHOOK_SECRET,
                b"whsec-test",
            )
            .unwrap(),
    )
    .execute(&env.state.db)
    .await
    .unwrap();
    let expires = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_hours(1))
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/repos/acme/web/installation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": 42 })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/42/access_tokens"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "token": INSTALLATION_TOKEN,
            "expires_at": expires.to_string(),
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/web"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": 777 })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/web/commits/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "sha": HEAD })))
        .mount(&server)
        .await;
    server
}

async fn git_columns(env: &Env, project: Uuid) -> (Option<i64>, bool) {
    sqlx::query_as("SELECT github_repo_id, via_app FROM git_sources WHERE project_id = $1")
        .bind(project)
        .fetch_one(&env.state.db)
        .await
        .unwrap()
}

async fn acme_web(env: &Env) -> (Uuid, Uuid) {
    project(
        &env.state,
        json!({
            "name": "web",
            "source": { "type": "git", "repository": "acme/web", "branch": "main" },
            "build": { "kind": "railpack" }
        }),
    )
    .await
}

#[tokio::test]
async fn install_token_scoped_to_repo() {
    let mut env = Env::new().await;
    let server = github_mock(&mut env).await;
    let (p, _) = acme_web(&env).await;
    // Cree via l'App : id du depot et lien enregistres.
    assert_eq!(git_columns(&env, p).await, (Some(777), true));
    deploy(&env.state, p).await;
    env.run_jobs().await;
    let requests = server.received_requests().await.unwrap();
    let minted: Vec<Value> = requests
        .iter()
        .filter(|r| r.url.path() == "/app/installations/42/access_tokens")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    // Creation : id inconnu, jeton limite par nom ; build : id connu, jeton
    // limite par id.
    assert_eq!(
        minted,
        vec![
            json!({ "repositories": ["web"], "permissions": { "contents": "read" } }),
            json!({ "repository_ids": [777], "permissions": { "contents": "read" } }),
        ]
    );
}

#[tokio::test]
async fn repo_id_mismatch_fails_build() {
    let mut env = Env::new().await;
    let _server = github_mock(&mut env).await;
    let (p, _) = acme_web(&env).await;
    // Le nom `acme/web` designe maintenant un autre depot que celui du projet.
    sqlx::query("UPDATE git_sources SET github_repo_id = 1 WHERE project_id = $1")
        .bind(p)
        .execute(&env.state.db)
        .await
        .unwrap();
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert!(builds(&env.orders()).is_empty());
    let d = env.get(id).await;
    assert_eq!(d["status"], "failed");
    assert!(
        d["error"]
            .as_str()
            .unwrap()
            .contains("Le dépôt a changé d'identité"),
        "{d}"
    );
}

#[tokio::test]
async fn first_build_keeps_the_repo_id_of_an_existing_project() {
    let mut env = Env::new().await;
    let _server = github_mock(&mut env).await;
    let (p, _) = acme_web(&env).await;
    sqlx::query(
        "UPDATE git_sources SET github_repo_id = NULL, via_app = false WHERE project_id = $1",
    )
    .bind(p)
    .execute(&env.state.db)
    .await
    .unwrap();
    deploy(&env.state, p).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()).len(), 1);
    assert_eq!(git_columns(&env, p).await, (Some(777), true));
}

/// Installation gardee en cache, puis depot sorti de l'App : le jeton est
/// refuse (422), l'installation est redemandee (404) et le message reste
/// celui de l'App desinstallee.
#[tokio::test]
async fn cached_installation_refused_is_looked_up_again() {
    let mut env = Env::new().await;
    let server = github_mock(&mut env).await;
    let (p, _) = acme_web(&env).await;
    // Installation mise en cache a la creation du projet (lien a l'App).
    assert!(git_columns(&env, p).await.1);
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/app/installations/42/access_tokens"))
        .respond_with(ResponseTemplate::new(422))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/web/installation"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    let d = env.get(id).await;
    assert_eq!(d["status"], "failed");
    assert!(
        d["error"].as_str().unwrap().contains("plus installée"),
        "{d}"
    );
    let requests = server.received_requests().await.unwrap();
    assert!(
        requests
            .iter()
            .any(|q| q.url.path() == "/repos/acme/web/installation"),
        "installation redemandee"
    );
}

#[tokio::test]
async fn installation_404_fails_for_app_project() {
    let mut env = Env::new().await;
    let server = github_mock(&mut env).await;
    let (p, _) = acme_web(&env).await;
    assert!(git_columns(&env, p).await.1);
    // L'App n'est plus installee sur le depot.
    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/web/installation"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/web/commits/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "sha": HEAD })))
        .mount(&server)
        .await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert!(builds(&env.orders()).is_empty(), "pas de clone anonyme");
    let d = env.get(id).await;
    assert_eq!(d["status"], "failed");
    assert!(
        d["error"].as_str().unwrap().contains("plus installée"),
        "{d}"
    );

    // Projet public ordinaire (non lie a l'App) : clone anonyme.
    sqlx::query("UPDATE git_sources SET via_app = false WHERE project_id = $1")
        .bind(p)
        .execute(&env.state.db)
        .await
        .unwrap();
    deploy(&env.state, p).await;
    env.run_jobs().await;
    let orders = env.orders();
    let ControlToAgent::Build(spec) = &orders[0] else {
        panic!("Build attendu : {orders:?}");
    };
    assert!(spec.git_token.is_none());
}

#[tokio::test]
async fn push_deploys_are_deduplicated_and_token_is_minted_at_dispatch() {
    let mut env = Env::new().await;
    let _server = github_mock(&mut env).await;

    let (p, environment) = project(
        &env.state,
        json!({
            "name": "web",
            "source": { "type": "git", "repository": "acme/web", "branch": "main" },
            "build": { "kind": "railpack" }
        }),
    )
    .await;
    // Deux livraisons du meme commit : un seul deploiement.
    let payload = json!({ "project_id": p, "environment_id": environment, "commit_sha": COMMIT });
    for key in ["d1", "d2"] {
        jobs::enqueue(
            &env.state.db,
            JobKind::Deploy,
            payload.clone(),
            Some(key.into()),
        )
        .await
        .unwrap();
    }
    env.run_jobs().await;
    let orders = env.orders();
    assert_eq!(orders.len(), 1, "{orders:?}");
    let ControlToAgent::Build(spec) = &orders[0] else {
        panic!("Build attendu");
    };
    assert_eq!(
        spec.git_token.as_ref().map(|t| t.expose()),
        Some(INSTALLATION_TOKEN),
        "jeton d'installation obtenu a l'envoi"
    );
    assert_eq!(
        spec.source,
        BuildSource::Git {
            url: "https://github.com/acme/web".into(),
            branch: "main".into(),
            commit_sha: COMMIT.into(),
        }
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM deployments WHERE trigger = 'push'")
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let push = spec.deployment_id.0;
    env.build_ok(push).await;
    env.orders();
    env.deploy_ok(push).await;
    env.run_jobs().await;
    env.orders();

    // Deploiement manuel : la branche est resolue au lancement du build.
    let manual = deploy(&env.state, p).await;
    env.run_jobs().await;
    let orders = env.orders();
    let ControlToAgent::Build(spec) = &orders[0] else {
        panic!("Build attendu : {orders:?}");
    };
    assert_eq!(spec.deployment_id.0, manual);
    assert!(matches!(&spec.source, BuildSource::Git { commit_sha, .. } if commit_sha == HEAD));
    assert_eq!(env.get(manual).await["commit_sha"], HEAD);

    // Le jeton n'est stocke nulle part en base.
    let dump: String = sqlx::query_scalar(
        "SELECT coalesce(string_agg(t::text, ' '), '') FROM ( \
           SELECT row_to_json(d)::text AS t FROM deployments d \
           UNION ALL SELECT row_to_json(j)::text FROM jobs j \
           UNION ALL SELECT row_to_json(a)::text FROM audit_events a) x",
    )
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    assert!(!dump.contains(INSTALLATION_TOKEN));
}

/// Deploiement en cours depuis plus de 10 min sans nouvelles : `failed`.
async fn presumed_failure(env: &mut Env, project: Uuid) -> Uuid {
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    env.advance_clock(Duration::from_secs(11 * 60));
    assert_eq!(orchestrator::sweep_stale(&env.state).await.unwrap(), 1);
    id
}

#[tokio::test]
async fn watchdog_stop_reported_cancelled_keeps_the_presumed_failure() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let id = presumed_failure(&mut env, p).await;
    // Agent connecte : il recoit le `Stop` du chien de garde et l'annule.
    assert_eq!(stops(&env.orders()), vec![id]);
    env.progress(id, Stage::Image, StageStatus::Cancelled).await;
    let d = env.get(id).await;
    assert_eq!(d["status"], "failed", "personne n'a annule");
    assert!(d["error"].as_str().unwrap().contains("10 minutes"));
    // Plus presume : la retention peut le nettoyer.
    env.run_jobs().await;
    assert_eq!(removals(&env.orders()), vec![id]);
}

#[tokio::test]
async fn reconnect_outcomes_override_a_presumed_failure_only_with_real_verdicts() {
    let mut env = Env::new().await;
    let (a, _) = image_project(&env.state, "alpha").await;
    let (b, _) = image_project(&env.state, "bravo").await;
    let (c, _) = image_project(&env.state, "charlie").await;
    let cancelled = deploy(&env.state, a).await;
    let served = deploy(&env.state, b).await;
    let broken = deploy(&env.state, c).await;
    env.run_jobs().await;
    env.orders();
    env.advance_clock(Duration::from_secs(11 * 60));
    assert_eq!(orchestrator::sweep_stale(&env.state).await.unwrap(), 3);
    env.orders();
    let outcome = |id: Uuid, stage, status| DeploymentOutcome {
        deployment_id: DeploymentId(id),
        stage,
        status,
    };
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![],
        in_progress: vec![],
        outcomes: vec![
            outcome(cancelled, Stage::Image, StageStatus::Cancelled),
            outcome(served, Stage::Switch, StageStatus::Succeeded),
            outcome(
                broken,
                Stage::Image,
                StageStatus::Failed {
                    message: "pull refuse : manifest unknown".into(),
                },
            ),
        ],
    }))
    .await;
    let d = env.get(cancelled).await;
    assert_eq!(d["status"], "failed");
    assert!(d["error"].as_str().unwrap().contains("10 minutes"));
    let d = env.get(served).await;
    assert_eq!(d["status"], "success");
    assert_eq!(d["current"], true);
    assert!(d["error"].is_null());
    let d = env.get(broken).await;
    assert_eq!(d["status"], "failed");
    assert!(d["error"].as_str().unwrap().contains("manifest unknown"));
    let step = &d["steps"][0];
    assert_eq!(step["status"], "failed");
    assert!(
        step["message"]
            .as_str()
            .unwrap()
            .contains("manifest unknown")
    );
}

#[tokio::test]
async fn full_agent_outbox_does_not_swallow_the_deploy_order() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.orders();
    // File d'envoi de l'agent pleine.
    while env
        .state
        .agents
        .send(ServerId(env.server), ControlToAgent::RequestMetrics)
        .is_ok()
    {}
    env.build_ok(id).await;
    env.orders();
    assert_eq!(env.status(id).await, "running");
    env.run_jobs().await;
    assert_eq!(
        deploys(&env.orders()),
        vec![id],
        "Deploy renvoye par une tache"
    );
}

#[tokio::test]
async fn success_after_a_late_cancel_clears_the_request() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let dev = login(&env.state, "developer").await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.build_ok(id).await;
    env.orders();
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{id}/cancel"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    // `Stop` arrive apres la bascule : trop tard, le deploiement aboutit.
    env.deploy_ok(id).await;
    let d = env.get(id).await;
    assert_eq!(d["status"], "success");
    assert_eq!(d["cancel_requested"], false);
}

#[tokio::test]
async fn project_delete_succeeds_with_the_agent_away() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    successful_deploy(&mut env, p).await;
    env.state.agents.disconnect(ServerId(env.server));
    let admin = login(&env.state, "admin").await;
    let r = send(
        &env.state,
        &admin,
        "DELETE",
        &format!("/api/projects/{p}"),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
}

/// Le dossier racine des reglages Git part avec l'ordre de build ; a la
/// racine (valeur vide), l'ordre n'en porte aucun.
#[tokio::test]
async fn build_order_carries_the_project_root_directory() {
    let mut env = Env::new().await;
    for (name, root, expected) in [
        ("web", "", None),
        ("mono", "apps/web", Some("apps/web".to_string())),
    ] {
        let (p, environment) = project(
            &env.state,
            json!({
                "name": name,
                "source": { "type": "git", "repository": format!("acme/{name}"), "branch": "main" },
                "build": { "kind": "railpack" }
            }),
        )
        .await;
        sqlx::query("UPDATE git_sources SET root_directory = $2 WHERE project_id = $1")
            .bind(p)
            .bind(root)
            .execute(&env.state.db)
            .await
            .unwrap();
        jobs::enqueue(
            &env.state.db,
            JobKind::Deploy,
            json!({ "project_id": p, "environment_id": environment, "commit_sha": COMMIT }),
            None,
        )
        .await
        .unwrap();
        env.run_jobs().await;
        let orders = env.orders();
        let ControlToAgent::Build(spec) = &orders[0] else {
            panic!("Build attendu : {orders:?}");
        };
        assert_eq!(spec.root_directory, expected, "{name}");
    }
}

/// Remplit la file d'envoi de l'agent (ordres sans effet).
fn fill_outbox(env: &Env) {
    while env
        .state
        .agents
        .send(ServerId(env.server), ControlToAgent::RequestMetrics)
        .is_ok()
    {}
}

/// Annulation demandee entre la fin du build et l'envoi de `Deploy` (file
/// d'envoi pleine, `Deploy` remis en file) : la tache qui reprend l'envoi
/// relit la demande sous verrou, n'envoie rien et termine en `cancelled`.
#[tokio::test]
async fn cancel_between_build_and_deploy_finishes_cancelled() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let dev = login(&env.state, "developer").await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.orders();
    fill_outbox(&env);
    env.build_ok(id).await;
    assert_eq!(env.status(id).await, "running");
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{id}/cancel"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    env.orders();
    env.run_jobs().await;
    assert!(
        deploys(&env.orders()).is_empty(),
        "aucun Deploy apres l'annulation"
    );
    assert_eq!(env.status(id).await, "cancelled");
}

/// Reconnexion avec la file d'envoi pleine : le premier ordre d'un
/// deploiement jamais envoye n'est pas seulement journalise, une tache le
/// renvoie.
#[tokio::test]
async fn reconcile_dispatch_on_a_full_outbox_is_retried_by_a_job() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    // Mis en file agent connecte (D7), agent coupe avant l'envoi.
    let id = deploy(&env.state, p).await;
    env.state.agents.disconnect(ServerId(env.server));
    env.run_jobs().await;
    assert_eq!(env.status(id).await, "running");
    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    fill_outbox(&env);
    env.agent_says(AgentToControl::State(AgentState::default()))
        .await;
    env.orders();
    env.run_jobs().await;
    assert_eq!(
        builds(&env.orders()),
        vec![id],
        "Build renvoye par une tache"
    );
}

/// `Deploy` perdu en route, renvoye a la reconnexion alors que la file
/// d'envoi est pleine : une tache le renvoie (il etait note comme parti).
#[tokio::test]
async fn resend_deploy_on_a_full_outbox_is_retried_by_a_job() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.build_ok(id).await;
    assert_eq!(deploys(&env.orders()), vec![id]);
    // `Deploy` jamais arrive : l'agent ne connait que l'issue du build.
    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    fill_outbox(&env);
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![],
        in_progress: vec![],
        outcomes: vec![DeploymentOutcome {
            deployment_id: DeploymentId(id),
            stage: Stage::Image,
            status: StageStatus::Succeeded,
        }],
    }))
    .await;
    env.orders();
    env.run_jobs().await;
    assert_eq!(
        deploys(&env.orders()),
        vec![id],
        "Deploy renvoye par une tache"
    );
    assert_eq!(env.status(id).await, "running");
}

/// Messages d'agents perdus par le suivi des deploiements (retard) : l'etat
/// complet est redemande a chaque agent connecte.
#[tokio::test]
async fn lagged_agent_events_request_a_full_state() {
    let mut env = Env::new().await;
    let events = env.state.agents.subscribe();
    let logs = env.state.agents.subscribe_logs();
    for _ in 0..2_000 {
        env.state.agents.publish(
            ServerId(env.server),
            AgentToControl::Error {
                code: 0,
                message: String::new(),
            },
        );
    }
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(orchestrator::run(env.state.clone(), events, logs, stop_rx));
    let mut asked = false;
    for _ in 0..100 {
        if env.take_state_requests() > 0 {
            asked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stop_tx.send(true).unwrap();
    run.await.unwrap();
    assert!(asked, "etat complet redemande apres la perte de messages");
}

/// Retards repetes : au plus un `RequestState` par agent par
/// `orchestrator::RESYNC_MIN_INTERVAL` (pas de surcharge quand le suivi est
/// deja en retard).
#[tokio::test(flavor = "current_thread")]
async fn repeated_lag_requests_state_at_most_once_per_interval() {
    let mut env = Env::new().await;
    let events = env.state.agents.subscribe();
    let logs = env.state.agents.subscribe_logs();
    let flood = |env: &Env| {
        for _ in 0..2_000 {
            env.state.agents.publish(
                ServerId(env.server),
                AgentToControl::Error {
                    code: 0,
                    message: String::new(),
                },
            );
        }
    };
    flood(&env);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(orchestrator::run(env.state.clone(), events, logs, stop_rx));
    let asked = |env: &mut Env| env.take_state_requests();
    let mut first = 0;
    for _ in 0..100 {
        first += asked(&mut env);
        if first > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(first, 1, "premier retard : etat redemande");
    // Second puis troisieme retard aussitot apres : pas de nouvelle demande
    // tout de suite...
    flood(&env);
    tokio::time::sleep(Duration::from_millis(300)).await;
    flood(&env);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let again = asked(&mut env);
    assert_eq!(again, 0, "etat redemande deux fois de suite");
    assert!(orchestrator::RESYNC_MIN_INTERVAL >= Duration::from_secs(5));
    // ... mais une, et une seule, a la fin de l'intervalle : les messages
    // perdus entre-temps sont rattrapes.
    tokio::time::sleep(orchestrator::RESYNC_MIN_INTERVAL).await;
    let trailing = asked(&mut env);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let after = asked(&mut env);
    stop_tx.send(true).unwrap();
    run.await.unwrap();
    assert_eq!(trailing, 1, "demande differee a la fin de l'intervalle");
    assert_eq!(after, 0, "une seule demande differee");
}

/// Erreur de base au milieu de la reconciliation (ici : mise a jour des
/// deploiements refusee) : la table des routes part quand meme.
#[tokio::test]
async fn routes_are_sent_even_when_the_reconcile_hits_a_database_error() {
    let mut env = Env::new().await;
    let (a, _) = image_project(&env.state, "alpha").await;
    let da = deploy(&env.state, a).await;
    env.run_jobs().await;
    assert_eq!(env.status(da).await, "running");
    env.orders();
    for sql in [
        "CREATE FUNCTION refuse_update() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'base indisponible'; END $$",
        "CREATE TRIGGER refuse_update BEFORE UPDATE ON deployments \
         FOR EACH ROW EXECUTE FUNCTION refuse_update()",
    ] {
        sqlx::query(sql).execute(&env.state.db).await.unwrap();
    }
    // En cours sur l'agent : `touch` met a jour le deploiement, refuse.
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![],
        in_progress: vec![DeploymentId(da)],
        outcomes: vec![],
    }))
    .await;
    let orders = env.orders();
    assert!(
        orders
            .iter()
            .any(|o| matches!(o, ControlToAgent::ApplyRoutes(_))),
        "table des routes envoyee malgre l'erreur : {orders:?}"
    );
}

/// Taches `notify` en file : (evenement, deploiement), dans l'ordre.
async fn notify_jobs(state: &AppState) -> Vec<(String, Uuid)> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT payload->>'event', payload->>'deployment_id' FROM jobs \
         WHERE kind = 'notify' ORDER BY created_at",
    )
    .fetch_all(&state.db)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(e, id)| (e, Uuid::parse_str(&id).unwrap()))
        .collect()
}

#[tokio::test]
async fn terminal_outcomes_queue_their_notification_when_smtp_is_on() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    // Sans SMTP (ni origine publique) : aucune tache.
    successful_deploy(&mut env, p).await;
    assert!(notify_jobs(&env.state).await.is_empty());

    env.state.cfg = Arc::new(
        Config::from_lookup(|name| match name {
            "CIPHERA_DATABASE_URL" => Some("postgres://u:p@127.0.0.1/c".to_string()),
            "CIPHERA_PUBLIC_URL" => Some("https://panel.example.com".to_string()),
            _ => None,
        })
        .unwrap(),
    );
    sqlx::query(
        "INSERT INTO smtp_settings (enabled, host, port, tls, from_address, from_name) \
         VALUES (true, 'smtp.example.com', 587, 'starttls', 'ciphera@example.com', 'Ciphera')",
    )
    .execute(&env.state.db)
    .await
    .unwrap();

    let ok = successful_deploy(&mut env, p).await;
    let failed = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.build_ok(failed).await;
    env.progress(
        failed,
        Stage::Start,
        StageStatus::Failed {
            message: "conteneur arrete".into(),
        },
    )
    .await;
    env.orders();
    // Echec presume puis verdict reel `success` a la reconnexion.
    let late = presumed_failure(&mut env, p).await;
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![],
        in_progress: vec![],
        outcomes: vec![DeploymentOutcome {
            deployment_id: DeploymentId(late),
            stage: Stage::Switch,
            status: StageStatus::Succeeded,
        }],
    }))
    .await;
    assert_eq!(env.status(late).await, "success");

    assert_eq!(
        notify_jobs(&env.state).await,
        vec![
            ("deploy_succeeded".to_string(), ok),
            ("deploy_failed".to_string(), failed),
            ("deploy_failed".to_string(), late),
            ("deploy_succeeded".to_string(), late),
        ]
    );
}

/// Apres un deploiement reussi, l'etat complet de l'agent est redemande
/// (utilisateur effectif des conteneurs, `runs_as_root`) sans attendre une
/// reconnexion.
#[tokio::test]
async fn state_is_requested_after_a_successful_deploy() {
    let mut env = Env::new().await;
    let (project, _) = image_project(&env.state, "web").await;
    assert_eq!(env.take_state_requests(), 0);
    let ok = successful_deploy(&mut env, project).await;
    assert_eq!(env.status(ok).await, "success");
    assert_eq!(env.take_state_requests(), 1, "une demande apres le succes");

    // Le `State` qui suit renseigne le badge.
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![RunningDeployment {
            deployment_id: DeploymentId(ok),
            service_id: shared::ids::ServiceId::new(),
            image: proto::ImageRef("x:1".into()),
            healthy: true,
            serving: true,
            runs_as_root: true,
        }],
        in_progress: Vec::new(),
        outcomes: Vec::new(),
    }))
    .await;
    let root: bool = sqlx::query_scalar("SELECT runs_as_root FROM deployments WHERE id = $1")
        .bind(ok)
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    assert!(root);
}

/// Un echec presume devenu reussite (verdict reel de l'agent) redemande aussi
/// l'etat complet de l'agent.
#[tokio::test]
async fn state_is_requested_when_a_presumed_failure_turns_into_success() {
    let mut env = Env::new().await;
    let (project, _) = image_project(&env.state, "web").await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    env.orders();
    env.advance_clock(Duration::from_secs(11 * 60));
    assert_eq!(orchestrator::sweep_stale(&env.state).await.unwrap(), 1);
    assert_eq!(env.status(id).await, "failed");
    env.orders();
    assert_eq!(env.take_state_requests(), 0);

    env.progress(id, Stage::Switch, StageStatus::Succeeded)
        .await;
    assert_eq!(env.status(id).await, "success");
    assert_eq!(env.take_state_requests(), 1);
}

/// Ordres `RemoveProject` recus par l'agent : (projet, volumes supprimes).
fn project_removals(orders: &[ControlToAgent]) -> Vec<(Uuid, bool)> {
    orders
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::RemoveProject {
                project_id,
                purge_volumes,
            } => Some((project_id.0, *purge_volumes)),
            _ => None,
        })
        .collect()
}

async fn pending_removals(env: &Env, project: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM project_removals WHERE project_id = $1")
        .bind(project)
        .fetch_one(&env.state.db)
        .await
        .unwrap()
}

/// Suppression : `RemoveProject` inscrit dans la transaction et envoye ;
/// renvoye a chaque etat de l'agent tant qu'il n'a pas accuse ; l'accuse
/// (de ce serveur seulement) retire la ligne.
#[tokio::test]
async fn project_delete_queues_remove_project_until_ack() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    successful_deploy(&mut env, p).await;
    let admin = login(&env.state, "admin").await;
    let bad = send(
        &env.state,
        &admin,
        "DELETE",
        &format!("/api/projects/{p}?purge_volumes=peut-etre"),
        None,
    )
    .await;
    assert_eq!(bad.status, 422, "{}", bad.raw);
    assert!(env.orders().is_empty(), "rien de supprime");
    let r = send(
        &env.state,
        &admin,
        "DELETE",
        &format!("/api/projects/{p}?purge_volumes=true"),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(project_removals(&env.orders()), vec![(p, true)]);
    assert_eq!(pending_removals(&env, p).await, 1);

    // Etat de l'agent (reconnexion, resynchronisation) sans accuse : renvoye.
    env.agent_says(AgentToControl::State(AgentState::default()))
        .await;
    assert_eq!(project_removals(&env.orders()), vec![(p, true)]);

    // Accuse d'un autre serveur : sans effet.
    orchestrator::on_agent_message(
        &env.state,
        ServerId::new(),
        AgentToControl::ProjectRemoved {
            project_id: ProjectId(p),
        },
    )
    .await;
    assert_eq!(pending_removals(&env, p).await, 1);

    env.agent_says(AgentToControl::ProjectRemoved {
        project_id: ProjectId(p),
    })
    .await;
    assert_eq!(pending_removals(&env, p).await, 0);
    env.agent_says(AgentToControl::State(AgentState::default()))
        .await;
    assert!(project_removals(&env.orders()).is_empty());
}

/// Agent absent a la suppression : le projet est supprime, `RemoveProject`
/// (volumes gardes par defaut) part a sa reconnexion.
#[tokio::test]
async fn remove_project_resent_after_reconnect() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    successful_deploy(&mut env, p).await;
    env.state.agents.disconnect(ServerId(env.server));
    let admin = login(&env.state, "admin").await;
    let r = send(
        &env.state,
        &admin,
        "DELETE",
        &format!("/api/projects/{p}"),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(pending_removals(&env, p).await, 1);

    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    env.agent_says(AgentToControl::State(AgentState::default()))
        .await;
    assert_eq!(project_removals(&env.orders()), vec![(p, false)]);
}

/// `cleaned_at` du deploiement (`None` : pas encore nettoye).
async fn cleaned(env: &Env, id: Uuid) -> Option<f64> {
    sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM cleaned_at)::float8 FROM deployments WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&env.state.db)
    .await
    .unwrap()
}

/// Deploiement en echec (healthcheck) apres `v1` servi : candidat au
/// nettoyage. Renvoie son identifiant, ordres lus.
async fn failed_deploy(env: &mut Env, project: Uuid) -> Uuid {
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    env.build_ok(id).await;
    env.orders();
    env.progress(
        id,
        Stage::Healthcheck,
        StageStatus::Failed {
            message: "healthcheck en echec".into(),
        },
    )
    .await;
    assert_eq!(env.status(id).await, "failed");
    id
}

fn running_deployment(id: Uuid, serving: bool) -> RunningDeployment {
    RunningDeployment {
        deployment_id: DeploymentId(id),
        service_id: shared::ids::ServiceId::new(),
        image: proto::ImageRef("x:1".into()),
        healthy: true,
        serving,
        runs_as_root: false,
    }
}

/// Le nettoyage n'est enregistre qu'a l'accuse de l'agent : un ordre perdu
/// avec la connexion (mis en file, jamais ecrit) repart a la reconnexion, et
/// le deploiement n'est plus proposable au retour arriere entre-temps.
#[tokio::test]
async fn cleaned_at_only_after_ack() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let v1 = successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    env.orders();
    let v2 = failed_deploy(&mut env, p).await;
    sqlx::query(
        "INSERT INTO deployment_logs (deployment_id, ts_ms, stream, line) \
         VALUES ($1, 0, 'stdout', 'ligne')",
    )
    .bind(v2)
    .execute(&env.state.db)
    .await
    .unwrap();

    // Ordre mis en file : pas encore nettoye.
    env.run_jobs().await;
    assert_eq!(removals(&env.orders()), vec![v2]);
    assert_eq!(cleaned(&env, v2).await, None, "aucun accuse");

    // Le deploiement en cours de retrait n'est plus proposable au retour
    // arriere (son image peut deja avoir disparu).
    let requested: Option<f64> = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM removal_requested_at)::float8 FROM deployments WHERE id = $1",
    )
    .bind(v2)
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    assert!(requested.is_some());

    // Connexion coupee avant l'ecriture : l'ordre en file est perdu.
    env.state.agents.disconnect(ServerId(env.server));
    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![running_deployment(v1, true)],
        in_progress: vec![],
        outcomes: vec![],
    }))
    .await;
    env.run_jobs().await;
    assert_eq!(
        removals(&env.orders()),
        vec![v2],
        "l'ordre repart a la reconnexion"
    );
    assert_eq!(cleaned(&env, v2).await, None);

    // Accuse d'un autre serveur : ignore.
    orchestrator::on_agent_message(
        &env.state,
        ServerId::new(),
        AgentToControl::DeploymentRemoved {
            deployment_id: DeploymentId(v2),
        },
    )
    .await;
    assert_eq!(cleaned(&env, v2).await, None);

    // Accuse de l'agent : nettoye, journaux supprimes, plus aucun ordre.
    env.agent_says(AgentToControl::DeploymentRemoved {
        deployment_id: DeploymentId(v2),
    })
    .await;
    assert!(cleaned(&env, v2).await.is_some());
    let logs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM deployment_logs WHERE deployment_id = $1")
            .bind(v2)
            .fetch_one(&env.state.db)
            .await
            .unwrap();
    assert_eq!(logs, 0, "journaux partis avec le deploiement");
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![running_deployment(v1, true)],
        in_progress: vec![],
        outcomes: vec![],
    }))
    .await;
    env.run_jobs().await;
    assert!(removals(&env.orders()).is_empty());

    // Le deploiement servi, jamais vise, reste en place.
    assert_eq!(cleaned(&env, v1).await, None);

    // Un accuse pour un deploiement en cours (non termine) ne le marque pas.
    let v3 = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![v3]);
    env.agent_says(AgentToControl::DeploymentRemoved {
        deployment_id: DeploymentId(v3),
    })
    .await;
    assert_eq!(env.status(v3).await, "running");
    assert_eq!(cleaned(&env, v3).await, None);
}

/// A chaque `State`, un deploiement rapporte par l'agent mais inconnu de la
/// base (projet supprime agent absent) ou deja nettoye est retire.
#[tokio::test]
async fn unknown_deployment_in_state_is_removed() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let live = successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    env.orders();
    let old = failed_deploy(&mut env, p).await;
    env.run_jobs().await;
    env.orders();
    env.agent_says(AgentToControl::DeploymentRemoved {
        deployment_id: DeploymentId(old),
    })
    .await;
    assert!(cleaned(&env, old).await.is_some());

    let unknown = Uuid::new_v4();
    let building = Uuid::new_v4();
    let state = AgentState {
        deployments: vec![
            running_deployment(live, true),
            running_deployment(old, false),
            running_deployment(unknown, false),
        ],
        in_progress: vec![DeploymentId(building)],
        outcomes: vec![],
    };
    env.agent_says(AgentToControl::State(state.clone())).await;
    let removed: HashSet<Uuid> = removals(&env.orders()).into_iter().collect();
    assert_eq!(removed, HashSet::from([old, unknown, building]));
    assert_eq!(env.status(live).await, "success", "le servi reste");

    // Projet supprime pendant l'absence de l'agent : ses conteneurs sont
    // retires a la reconnexion.
    env.state.agents.disconnect(ServerId(env.server));
    let admin = login(&env.state, "admin").await;
    let r = send(
        &env.state,
        &admin,
        "DELETE",
        &format!("/api/projects/{p}"),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    env.agent_says(AgentToControl::State(AgentState {
        deployments: vec![running_deployment(live, true)],
        in_progress: vec![],
        outcomes: vec![],
    }))
    .await;
    assert_eq!(removals(&env.orders()), vec![live]);
}

/// Au plus 10 deploiements en file par environnement : au-dela, 429
/// `too_many_queued` et rien n'est enregistre (manuel et rollback).
#[tokio::test]
async fn queued_cap_returns_429() {
    let mut env = Env::new().await;
    let (p, environment) = image_project(&env.state, "web").await;
    let served = successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    env.orders();
    for _ in 0..10 {
        deploy(&env.state, p).await;
    }
    let dev = login(&env.state, "developer").await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{p}/deployments"),
        Some(json!({ "environment": "production" })),
    )
    .await;
    assert_eq!(r.status, 429, "{}", r.raw);
    assert_eq!(r.code(), "too_many_queued");
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{served}/rollback"),
        None,
    )
    .await;
    assert_eq!(r.status, 429, "{}", r.raw);
    assert_eq!(r.code(), "too_many_queued");
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM deployments WHERE environment_id = $1 AND status = 'queued'",
    )
    .bind(environment)
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    assert_eq!(queued, 10);
}

/// Erreur durable de GitHub (requete refusee) : le deploiement echoue tout
/// de suite avec sa cause, sans attendre le chien de garde.
#[tokio::test]
async fn github_durable_error_fails_deployment() {
    let mut env = Env::new().await;
    let server = github_mock(&mut env).await;
    let (p, _) = acme_web(&env).await;
    server.reset().await;
    let expires = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_hours(1))
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/repos/acme/web/installation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": 42 })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/app/installations/42/access_tokens"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "token": INSTALLATION_TOKEN,
            "expires_at": expires.to_string(),
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/web"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert!(builds(&env.orders()).is_empty());
    let d = env.get(id).await;
    assert_eq!(d["status"], "failed");
    assert!(d["error"].as_str().unwrap().starts_with("GitHub : "), "{d}");
}

/// Tache de deploiement morte (GitHub en panne a chaque tentative) : son
/// deploiement finit `failed` au lieu de rester en cours sans ordre.
#[tokio::test]
async fn dead_job_fails_deployment() {
    let mut env = Env::new().await;
    let server = github_mock(&mut env).await;
    let (p, _) = acme_web(&env).await;
    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/web/installation"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let id = deploy(&env.state, p).await;
    sqlx::query("UPDATE jobs SET max_attempts = 1 WHERE kind = 'deploy'")
        .execute(&env.state.db)
        .await
        .unwrap();
    let handlers = orchestrator::register(
        control_plane::jobs::worker::Handlers::new(),
        env.state.clone(),
    );
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let mut cfg = control_plane::jobs::worker::WorkerConfig::new("t".into());
    cfg.poll_interval = Duration::from_millis(50);
    let w = tokio::spawn(control_plane::jobs::worker::run(
        env.state.db.clone(),
        env.state.clock.clone(),
        handlers,
        cfg,
        stop_rx,
    ));
    let mut status = String::new();
    for _ in 0..200 {
        status = env.status(id).await;
        if status == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop_tx.send(true).unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(10), w).await;
    assert_eq!(status, "failed");
    let error: String = sqlx::query_scalar("SELECT error FROM deployments WHERE id = $1")
        .bind(id)
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    assert!(error.contains("GitHub"), "{error}");
    assert!(builds(&env.orders()).is_empty());
}

/// Nettoyage d'un environnement deja en file : pas de seconde tache (une
/// reconnexion, ou deux fins de deploiement, n'en empilent pas).
#[tokio::test]
async fn cleanup_job_deduplicated() {
    let mut env = Env::new().await;
    let (p, environment) = image_project(&env.state, "web").await;
    successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    failed_deploy(&mut env, p).await;
    env.orders();
    for _ in 0..3 {
        env.agent_says(AgentToControl::State(AgentState::default()))
            .await;
    }
    let cleanups: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'cleanup' AND status = 'queued' \
         AND payload->>'environment_id' = $1",
    )
    .bind(environment.to_string())
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    assert_eq!(cleanups, 1);
}

/// Ligne du projet dans `GET /api/projects` et detail `GET /api/projects/{id}`
/// (memes statut et echec).
async fn project_row(state: &AppState, project: Uuid) -> Value {
    let viewer = login(state, "viewer").await;
    let list = send(state, &viewer, "GET", "/api/projects", None).await;
    assert_eq!(list.status, 200, "{}", list.raw);
    let row = list
        .json()
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == project.to_string())
        .cloned()
        .unwrap();
    let detail = send(
        state,
        &viewer,
        "GET",
        &format!("/api/projects/{project}"),
        None,
    )
    .await;
    assert_eq!(detail.status, 200, "{}", detail.raw);
    let d = detail.json();
    assert_eq!(d["status"], row["status"], "liste et detail");
    assert_eq!(d["last_failure"], row["last_failure"], "liste et detail");
    row
}

/// R63 : un projet Compose dont le premier deploiement est refuse par la
/// politique Compose n'est plus « jamais deploye ». L'agent reverifie
/// l'ensemble Compose au demarrage et signale le refus (« Compose : … ») a
/// l'etape `start` (crates/agent/src/deploy.rs, `DeployError::Compose`).
#[tokio::test]
async fn compose_refusal_marks_the_project_failed_not_never_deployed() {
    let mut env = Env::new().await;
    let (p, environment) = project(
        &env.state,
        json!({
            "name": "trading-signals",
            "source": { "type": "git", "repository": "acme/trading-signals", "branch": "main" },
            "build": { "kind": "compose", "path": "compose.yaml", "service": "web" }
        }),
    )
    .await;
    let row = project_row(&env.state, p).await;
    assert_eq!(row["status"], "none", "jamais tente");
    assert_eq!(row["last_failure"], Value::Null);

    jobs::enqueue(
        &env.state.db,
        JobKind::Deploy,
        json!({ "project_id": p, "environment_id": environment, "commit_sha": COMMIT }),
        None,
    )
    .await
    .unwrap();
    env.run_jobs().await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM deployments WHERE project_id = $1")
        .bind(p)
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    assert_eq!(project_row(&env.state, p).await["status"], "building");
    for stage in [Stage::Clone, Stage::Build] {
        env.progress(id, stage, StageStatus::Started).await;
        env.progress(id, stage, StageStatus::Succeeded).await;
    }
    env.build_ok(id).await;
    env.orders();
    env.progress(id, Stage::Start, StageStatus::Started).await;
    env.progress(
        id,
        Stage::Start,
        StageStatus::Failed {
            message: "Compose : networks refusé (réseau externe)".into(),
        },
    )
    .await;
    assert_eq!(env.status(id).await, "failed");

    let row = project_row(&env.state, p).await;
    assert_eq!(row["status"], "failed");
    assert_eq!(row["last_failure"], json!({ "stage": "start" }));
}

/// R63 : un deploiement qui echoue avant toute etape (aucun serveur) rend
/// le projet en echec, sans etape nommee.
#[tokio::test]
async fn failure_before_any_stage_is_a_failure_without_stage() {
    let env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    // Mis en file, puis serveur revoque avant le demarrage (une demande
    // manuelle vers un serveur revoque est refusee d'emblee).
    let id = deploy(&env.state, p).await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(env.server)
        .execute(&env.state.db)
        .await
        .unwrap();
    env.run_jobs().await;
    assert_eq!(env.status(id).await, "failed");
    let row = project_row(&env.state, p).await;
    assert_eq!(row["status"], "failed");
    assert_eq!(row["last_failure"], json!({ "stage": null }));
}

/// R63 : l'echec d'une nouvelle version laisse le projet en ligne (l'ancienne
/// sert) mais le signale ; un succes suivant l'efface.
#[tokio::test]
async fn failed_new_version_keeps_running_but_is_reported() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    successful_deploy(&mut env, p).await;
    let row = project_row(&env.state, p).await;
    assert_eq!(row["status"], "running");
    assert_eq!(row["last_failure"], Value::Null);

    let v2 = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.orders();
    env.progress(v2, Stage::Image, StageStatus::Started).await;
    env.progress(
        v2,
        Stage::Image,
        StageStatus::Failed {
            message: "image introuvable".into(),
        },
    )
    .await;
    let row = project_row(&env.state, p).await;
    assert_eq!(row["status"], "running", "l'ancienne version sert");
    assert_eq!(row["last_failure"], json!({ "stage": "image" }));

    env.run_jobs().await;
    env.orders();
    successful_deploy(&mut env, p).await;
    assert_eq!(
        project_row(&env.state, p).await["last_failure"],
        Value::Null
    );
}

/// R63 : un rollback rate est signale comme tout deploiement en echec ; un
/// rollback reussi ensuite l'efface.
#[tokio::test]
async fn failed_rollback_is_reported_then_cleared_by_a_successful_one() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let v1 = successful_deploy(&mut env, p).await;
    successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    env.orders();

    let rb = rollback_to(&env.state, v1).await;
    env.run_jobs().await;
    env.orders();
    env.progress(rb, Stage::Start, StageStatus::Started).await;
    env.progress(
        rb,
        Stage::Start,
        StageStatus::Failed {
            message: "demarrage impossible".into(),
        },
    )
    .await;
    assert_eq!(env.status(rb).await, "failed");
    let row = project_row(&env.state, p).await;
    assert_eq!(row["status"], "running", "v2 sert toujours");
    assert_eq!(row["last_failure"], json!({ "stage": "start" }));

    env.run_jobs().await;
    env.orders();
    let rb = rollback_to(&env.state, v1).await;
    env.run_jobs().await;
    env.orders();
    env.deploy_ok(rb).await;
    assert_eq!(env.status(rb).await, "success");
    let row = project_row(&env.state, p).await;
    assert_eq!(row["status"], "running");
    assert_eq!(row["last_failure"], Value::Null);
}

/// R63 : une annulation n'est pas un echec. Annulation seule : « jamais
/// deploye » ; annulation apres un echec : l'echec reste signale.
#[tokio::test]
async fn cancellation_is_not_a_failure_and_does_not_hide_one() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;

    // En file puis annule, sans autre tentative.
    let first = deploy(&env.state, p).await;
    cancel_queued(&env.state, first).await;
    let row = project_row(&env.state, p).await;
    assert_eq!(row["status"], "none", "annulation seule");
    assert_eq!(row["last_failure"], Value::Null);

    // Echec, puis un nouveau deploiement annule en file : l'echec reste.
    let failed = deploy(&env.state, p).await;
    env.run_jobs().await;
    env.orders();
    env.progress(failed, Stage::Image, StageStatus::Started)
        .await;
    env.progress(
        failed,
        Stage::Image,
        StageStatus::Failed {
            message: "pull refuse".into(),
        },
    )
    .await;
    assert_eq!(env.status(failed).await, "failed");
    let next = deploy(&env.state, p).await;
    cancel_queued(&env.state, next).await;
    let row = project_row(&env.state, p).await;
    assert_eq!(row["status"], "failed");
    assert_eq!(row["last_failure"], json!({ "stage": "image" }));
}

/// Rollback vers `target` par l'API (developer) ; renvoie le nouveau
/// deploiement.
async fn rollback_to(state: &AppState, target: Uuid) -> Uuid {
    let dev = login(state, "developer").await;
    let r = send(
        state,
        &dev,
        "POST",
        &format!("/api/deployments/{target}/rollback"),
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap()
}

/// Annule un deploiement en file (annulation immediate).
async fn cancel_queued(state: &AppState, id: Uuid) {
    let dev = login(state, "developer").await;
    let r = send(
        state,
        &dev,
        "POST",
        &format!("/api/deployments/{id}/cancel"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["status"], "cancelled");
}

// ---------------------------------------------------------------------------
// v0.2, tranche 2 : chaque environnement deploie sur son serveur.

/// Serveur distant enregistre (noeud), son agent simule connecte.
async fn remote_server(env: &Env) -> (Uuid, mpsc::Receiver<ControlToAgent>) {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, $2, 'remote', 'node', $1::text)",
    )
    .bind(id)
    .bind(format!("noeud-{}", id.simple()))
    .execute(&env.state.db)
    .await
    .unwrap();
    let rx = env.state.agents.attach_channel(ServerId(id));
    (id, rx)
}

/// Ordres en attente sur la file d'un agent simule (hors `RequestState`).
fn drain(rx: &mut mpsc::Receiver<ControlToAgent>) -> Vec<ControlToAgent> {
    let mut out = Vec::new();
    while let Ok(m) = rx.try_recv() {
        if !matches!(m, ControlToAgent::RequestState) {
            out.push(m);
        }
    }
    out
}

/// Environnement `name` du projet (image), place sur `server`, reglages
/// copies de la production.
async fn add_environment(state: &AppState, project: Uuid, name: &str, server: Uuid) -> Uuid {
    let actor = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, email, password_hash, role) VALUES ($1, $2, 'x', 'owner')")
        .bind(actor)
        .bind(format!("{actor}@example.test"))
        .execute(&state.db)
        .await
        .unwrap();
    let mut tx = state.db.begin().await.unwrap();
    let created = envs::create(
        &mut tx,
        &state.secrets,
        project,
        NewEnvironment {
            name,
            server,
            branch: None,
            copy_from: None,
            copy_secrets: false,
            actor,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    created.id
}

/// Deploiement manuel de l'environnement `name` par l'API (developer).
async fn deploy_to(state: &AppState, project: Uuid, name: &str) -> Reply {
    let dev = login(state, "developer").await;
    send(
        state,
        &dev,
        "POST",
        &format!("/api/projects/{project}/deployments"),
        Some(json!({ "environment": name })),
    )
    .await
}

fn reply_id(r: &Reply) -> Uuid {
    Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap()
}

async fn deployment_server(state: &AppState, id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT server_id FROM deployments WHERE id = $1")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .unwrap()
}

async fn deployment_count(state: &AppState, environment: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM deployments WHERE environment_id = $1")
        .bind(environment)
        .fetch_one(&state.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn deployment_runs_on_the_environment_server() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let (remote, mut remote_rx) = remote_server(&env).await;
    add_environment(&env.state, p, "staging", remote).await;

    let r = deploy_to(&env.state, p, "staging").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let id = reply_id(&r);
    env.run_jobs().await;
    assert_eq!(deployment_server(&env.state, id).await, Some(remote));
    assert!(
        builds(&env.orders()).is_empty(),
        "rien sur le serveur local"
    );
    assert_eq!(builds(&drain(&mut remote_rx)), vec![id]);

    // La production reste sur le serveur local.
    let prod = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert_eq!(deployment_server(&env.state, prod).await, Some(env.server));
}

#[tokio::test]
async fn drained_server_keeps_deploying_its_environments() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let (remote, mut remote_rx) = remote_server(&env).await;
    add_environment(&env.state, p, "staging", remote).await;
    sqlx::query("UPDATE servers SET draining_at = now() WHERE id = $1")
        .bind(remote)
        .execute(&env.state.db)
        .await
        .unwrap();

    let r = deploy_to(&env.state, p, "staging").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let id = reply_id(&r);
    env.run_jobs().await;
    assert_eq!(deployment_server(&env.state, id).await, Some(remote));
    assert_eq!(builds(&drain(&mut remote_rx)), vec![id]);
    assert!(builds(&env.orders()).is_empty());
}

#[tokio::test]
async fn revoked_server_fails_the_deployment_with_a_reason() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let (remote, mut remote_rx) = remote_server(&env).await;
    let staging = add_environment(&env.state, p, "staging", remote).await;

    // Mis en file avant la revocation.
    let r = deploy_to(&env.state, p, "staging").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let id = reply_id(&r);
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(remote)
        .execute(&env.state.db)
        .await
        .unwrap();
    env.run_jobs().await;
    let d = env.get(id).await;
    assert_eq!(d["status"], "failed");
    assert_eq!(
        d["error"],
        "Le serveur de cet environnement a été révoqué : déplacez l'environnement."
    );
    assert!(
        drain(&mut remote_rx).is_empty(),
        "aucun ordre au serveur revoque"
    );
    assert!(
        builds(&env.orders()).is_empty(),
        "jamais replie sur le local"
    );

    // Une nouvelle demande est refusee tout de suite.
    let r = deploy_to(&env.state, p, "staging").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "server_revoked");
    assert_eq!(deployment_count(&env.state, staging).await, 1);
}

#[tokio::test]
async fn manual_deploy_to_offline_server_is_refused() {
    let mut env = Env::new().await;
    let (p, prod) = image_project(&env.state, "web").await;
    let (remote, _remote_rx) = remote_server(&env).await;
    let staging = add_environment(&env.state, p, "staging", remote).await;
    env.state.agents.disconnect(ServerId(remote));

    let r = deploy_to(&env.state, p, "staging").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "server_offline");
    assert_eq!(deployment_count(&env.state, staging).await, 0);

    // Redeploiement de la production, serveur local hors ligne : refuse.
    env.state.agents.disconnect(ServerId(env.server));
    let dev = login(&env.state, "developer").await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{p}/redeploy"),
        None,
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "server_offline");
    assert_eq!(deployment_count(&env.state, prod).await, 0);

    // Agent revenu : accepte.
    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
}

#[tokio::test]
async fn rollback_to_an_image_on_the_old_server_is_refused() {
    let mut env = Env::new().await;
    let (p, prod) = image_project(&env.state, "web").await;
    let v1 = successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    env.orders();
    // L'environnement a change de serveur : l'image de v1 est restee sur
    // l'ancien.
    let (remote, mut remote_rx) = remote_server(&env).await;
    sqlx::query("UPDATE environments SET server_id = $2 WHERE id = $1")
        .bind(prod)
        .bind(remote)
        .execute(&env.state.db)
        .await
        .unwrap();
    let before = deployment_count(&env.state, prod).await;

    let dev = login(&env.state, "developer").await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{v1}/rollback"),
        None,
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "rollback_other_server");
    assert_eq!(deployment_count(&env.state, prod).await, before);
    env.run_jobs().await;
    assert!(env.orders().is_empty(), "rien renvoye a l'ancien serveur");
    assert!(drain(&mut remote_rx).is_empty());
}

#[tokio::test]
async fn restart_targets_the_requested_environment() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let staging = add_environment(&env.state, p, "staging", env.server).await;
    let prod_v1 = successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    env.orders();

    let r = deploy_to(&env.state, p, "staging").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let staging_v1 = reply_id(&r);
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![staging_v1]);
    env.build_ok(staging_v1).await;
    assert_eq!(deploys(&env.orders()), vec![staging_v1]);
    env.deploy_ok(staging_v1).await;
    assert_eq!(env.status(staging_v1).await, "success");
    env.run_jobs().await;
    env.orders();

    let actor: Uuid = sqlx::query_scalar("SELECT id FROM users LIMIT 1")
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    let target = services::act(
        &env.state,
        actor,
        p,
        Target::Environment(staging),
        Action::Restart,
    )
    .await
    .unwrap();
    assert_eq!(target, staging_v1);
    let restarts: Vec<Uuid> = env
        .orders()
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::Restart { deployment_id } => Some(deployment_id.0),
            _ => None,
        })
        .collect();
    assert_eq!(restarts, vec![staging_v1]);

    // Un environnement d'un autre projet : introuvable.
    let (other, _) = image_project(&env.state, "api").await;
    assert!(matches!(
        services::act(
            &env.state,
            actor,
            other,
            Target::Environment(staging),
            Action::Restart
        )
        .await,
        Err(services::ActionError::NotFound)
    ));

    // La route sans environnement vise toujours la production.
    let dev = login(&env.state, "developer").await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{p}/restart"),
        None,
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(r.json()["deployment_id"], prod_v1.to_string());
}

#[tokio::test]
async fn rollback_to_offline_or_revoked_server_is_refused() {
    let mut env = Env::new().await;
    let (p, prod) = image_project(&env.state, "web").await;
    let v1 = successful_deploy(&mut env, p).await;
    env.run_jobs().await;
    env.orders();
    let before = deployment_count(&env.state, prod).await;
    let dev = login(&env.state, "developer").await;
    let path = format!("/api/deployments/{v1}/rollback");

    // Agent hors ligne : refus explique (D7), rien en file.
    env.state.agents.disconnect(ServerId(env.server));
    let r = send(&env.state, &dev, "POST", &path, None).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "server_offline");
    assert_eq!(deployment_count(&env.state, prod).await, before);

    // Serveur revoque (la source y est aussi) : refus immediat.
    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(env.server)
        .execute(&env.state.db)
        .await
        .unwrap();
    let r = send(&env.state, &dev, "POST", &path, None).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "server_revoked");
    assert_eq!(deployment_count(&env.state, prod).await, before);
    env.run_jobs().await;
    assert!(env.orders().is_empty());
}

#[tokio::test]
async fn deploy_without_any_server_is_refused_with_no_server() {
    // Instance sans aucun serveur enregistre : la production n'a pas de
    // serveur et ne peut pas en recevoir.
    let (state, _pg) = common::state().await;
    let (p, prod) = image_project(&state, "web").await;
    let r = deploy_to(&state, p, "production").await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "no_server");
    assert_eq!(
        r.json()["error"]["message"],
        "Aucun serveur n'est attribué à cet environnement."
    );
    assert_eq!(deployment_count(&state, prod).await, 0);
}

#[tokio::test]
async fn queued_deployment_without_any_server_fails_at_start() {
    // Chemin « aucun serveur » de `start_next` : deploiement deja en file
    // (cree avant la disparition de tout serveur), environnement sans
    // serveur, aucun serveur local.
    let (state, _pg) = common::state().await;
    let (p, prod) = image_project(&state, "web").await;
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO deployments (id, project_id, environment_id, trigger, created_at) \
         VALUES ($1, $2, $3, 'manual', now())",
    )
    .bind(id)
    .bind(p)
    .bind(prod)
    .execute(&state.db)
    .await
    .unwrap();
    orchestrator::advance(&state, prod).await.unwrap();
    let (status, error, server): (String, Option<String>, Option<Uuid>) =
        sqlx::query_as("SELECT status, error, server_id FROM deployments WHERE id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(status, "failed");
    assert_eq!(
        error.as_deref(),
        Some("Aucun serveur enregistré pour exécuter le déploiement.")
    );
    assert_eq!(server, None);
}

/// Revue P04 (I2) : apres son premier succes pendant un deplacement, le
/// nouveau serveur recoit la table des routes avec les domaines de
/// l'environnement (la table envoyee avant `Deploy` ne les avait pas).
#[tokio::test]
async fn routes_reach_the_new_server_after_its_first_success() {
    let env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let prod: Uuid = sqlx::query_scalar(
        "SELECT id FROM environments WHERE project_id = $1 AND name = 'production'",
    )
    .bind(p)
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    let service: Uuid = sqlx::query_scalar(
        "UPDATE services SET internal_port = 3000 WHERE environment_id = $1 RETURNING id",
    )
    .bind(prod)
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    let host = "moved.example.com";
    sqlx::query(
        "INSERT INTO domains (id, project_id, environment_id, service_id, host, path_prefix, \
         generated, is_primary, redirect, dns_status, dns_checked_at) \
         VALUES ($1, $2, $3, $4, $5, '/', false, true, false, 'ok', now())",
    )
    .bind(Uuid::new_v4())
    .bind(p)
    .bind(prod)
    .bind(service)
    .bind(host)
    .execute(&env.state.db)
    .await
    .unwrap();
    let (b, mut b_rx) = remote_server(&env).await;
    sqlx::query(
        "UPDATE environments SET moving_from = server_id, server_id = $2, \
         move_started_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(prod)
    .bind(b)
    .execute(&env.state.db)
    .await
    .unwrap();

    let r = deploy_to(&env.state, p, "production").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let id = reply_id(&r);
    env.run_jobs().await;
    assert_eq!(builds(&drain(&mut b_rx)), vec![id]);
    let from_b = |stage, status| {
        orchestrator::on_agent_message(
            &env.state,
            ServerId(b),
            AgentToControl::DeployProgress {
                deployment_id: DeploymentId(id),
                stage,
                status,
            },
        )
    };
    from_b(Stage::Image, StageStatus::Started).await;
    from_b(Stage::Image, StageStatus::Succeeded).await;
    let before = drain(&mut b_rx);
    let tables: Vec<&Vec<proto::Route>> = before
        .iter()
        .filter_map(|m| match m {
            ControlToAgent::ApplyRoutes(t) => Some(t),
            _ => None,
        })
        .collect();
    assert!(!tables.is_empty(), "table avant Deploy : {before:?}");
    assert!(
        tables.iter().all(|t| t.iter().all(|r| r.host != host)),
        "pas encore de route sur B avant le succes"
    );
    for stage in [Stage::Start, Stage::Healthcheck, Stage::Switch] {
        from_b(stage, StageStatus::Started).await;
        from_b(stage, StageStatus::Succeeded).await;
    }
    assert_eq!(env.status(id).await, "success");
    let after = drain(&mut b_rx);
    let last = after
        .iter()
        .rev()
        .find_map(|m| match m {
            ControlToAgent::ApplyRoutes(t) => Some(t),
            _ => None,
        })
        .unwrap_or_else(|| panic!("table envoyee apres le succes : {after:?}"));
    assert!(last.iter().any(|r| r.host == host), "{last:?}");
}

// ---------------------------------------------------------------------------
// v0.2, tranche 2, tache 7 : routes existantes par environnement.

#[tokio::test]
async fn redeploy_staging_does_not_touch_production() {
    let mut env = Env::new().await;
    let (p, prod) = image_project(&env.state, "web").await;
    let staging = add_environment(&env.state, p, "staging", env.server).await;
    let dev = login(&env.state, "developer").await;

    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{p}/redeploy?env=staging"),
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.json()["environment"], "staging");
    let id = reply_id(&r);
    let environment: Uuid =
        sqlx::query_scalar("SELECT environment_id FROM deployments WHERE id = $1")
            .bind(id)
            .fetch_one(&env.state.db)
            .await
            .unwrap();
    assert_eq!(environment, staging);
    assert_eq!(deployment_count(&env.state, prod).await, 0);
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);

    // Un second redeploiement de staging est refuse (deja en cours) ; la
    // production, elle, reste libre.
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{p}/redeploy?env=staging"),
        None,
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "deployment_in_progress");
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{p}/redeploy"),
        None,
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.json()["environment"], "production");

    // Serveur de staging revoque : 409 `server_revoked`, rien de cree.
    let (remote, _rx) = remote_server(&env).await;
    let qa = add_environment(&env.state, p, "qa", remote).await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(remote)
        .execute(&env.state.db)
        .await
        .unwrap();
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{p}/redeploy?env=qa"),
        None,
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "server_revoked");
    assert_eq!(deployment_count(&env.state, qa).await, 0);
}

#[tokio::test]
async fn deployments_are_filtered_by_environment() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    add_environment(&env.state, p, "staging", env.server).await;
    let prod = successful_deploy(&mut env, p).await;
    let r = deploy_to(&env.state, p, "staging").await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let staging = reply_id(&r);
    let viewer = login(&env.state, "viewer").await;
    let list = |q: String| {
        let state = env.state.clone();
        let viewer = viewer.clone();
        async move {
            send(
                &state,
                &viewer,
                "GET",
                &format!("/api/deployments{q}"),
                None,
            )
            .await
        }
    };
    let ids = |v: Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap().to_string())
            .collect()
    };

    let r = list(format!("?project={p}&environment=staging")).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(ids(r.json()), vec![staging.to_string()]);
    let r = list(format!("?project={p}&environment=production")).await;
    assert_eq!(ids(r.json()), vec![prod.to_string()]);
    // Sans environnement : tout le projet, comme avant.
    let r = list(format!("?project={p}")).await;
    assert_eq!(ids(r.json()), vec![staging.to_string(), prod.to_string()]);
    // Environnement sans projet : filtre invalide ; inconnu : 404.
    assert_eq!(list("?environment=staging".into()).await.status, 422);
    let r = list(format!("?project={p}&environment=nope")).await;
    assert_eq!(r.status, 404, "{}", r.raw);
    assert_eq!(r.code(), "environment_not_found");
    // Environnement d'un autre projet : jamais atteint.
    let (other, _) = image_project(&env.state, "api").await;
    let r = list(format!("?project={other}&environment=staging")).await;
    assert_eq!(r.status, 404, "{}", r.raw);
}

/// Une annulation jamais lancee (`cancelled` sans `started_at` : annulee
/// en file, ou push ignore) n'est pas un deploiement pour les statistiques
/// du tableau de bord ; un deploiement lance compte, meme annule ensuite.
#[tokio::test]
async fn cancellations_never_started_are_not_counted() {
    let mut env = Env::new().await;
    let (p, _) = image_project(&env.state, "web").await;
    let first = deploy(&env.state, p).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![first]);
    let second = deploy(&env.state, p).await;
    let dev = login(&env.state, "developer").await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/deployments/{second}/cancel"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(env.status(second).await, "cancelled");

    let owner = login(&env.state, "owner").await;
    let o = send(&env.state, &owner, "GET", "/api/overview", None).await;
    assert_eq!(o.status, 200, "{}", o.raw);
    let o = o.json();
    assert_eq!(o["deployments_today"], 1, "{o}");
    assert_eq!(o["chart"]["deployments"]["total"], 1.0, "{o}");
    // La liste, elle, montre toujours les deux.
    assert_eq!(o["recent_deployments"].as_array().unwrap().len(), 2, "{o}");
}

/// Precision P05 : chaque `Build` et chaque `Deploy` envoye a un agent v8
/// porte l'environnement (l'agent range ses deploiements par environnement
/// pour `RemoveEnvironment`).
#[tokio::test]
async fn build_and_deploy_orders_carry_the_environment() {
    let mut env = Env::new().await;
    let (p, prod) = image_project(&env.state, "web").await;
    let id = deploy(&env.state, p).await;
    env.run_jobs().await;
    let orders = env.orders();
    let build = orders
        .iter()
        .find_map(|o| match o {
            ControlToAgent::Build(spec) if spec.deployment_id.0 == id => Some(spec.clone()),
            _ => None,
        })
        .expect("Build envoye");
    assert_eq!(build.environment_id, Some(shared::ids::EnvironmentId(prod)));
    env.build_ok(id).await;
    let orders = env.orders();
    let deploy = orders
        .iter()
        .find_map(|o| match o {
            ControlToAgent::Deploy(spec) if spec.deployment_id.0 == id => Some(spec.clone()),
            _ => None,
        })
        .expect("Deploy envoye");
    assert_eq!(
        deploy.environment_id,
        Some(shared::ids::EnvironmentId(prod))
    );
}

/// Retention et deplacement (tache 8) : pendant un deplacement, rien n'est
/// retire sur l'ancien serveur ; ensuite ses deploiements ne comptent plus
/// dans les images gardees, mais aucun `RemoveDeployment` n'y part tant que
/// le retrait de l'environnement (`RemoveEnvironment`, qui les couvre) y
/// est en attente. Un deploiement reste sur un serveur revoque est marque
/// nettoye sans ordre (rien ne peut plus lui etre envoye).
#[tokio::test]
async fn retention_spares_the_old_server_of_a_move() {
    let mut env = Env::new().await;
    let (p, prod) = image_project(&env.state, "web").await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(successful_deploy(&mut env, p).await);
    }
    env.run_jobs().await;
    assert!(removals(&env.orders()).is_empty(), "3 images gardees sur 5");
    let (remote, mut remote_rx) = remote_server(&env).await;
    // Deplacement en cours vers le serveur distant.
    sqlx::query(
        "UPDATE environments SET moving_from = server_id, server_id = $2, \
         move_started_at = now() WHERE id = $1",
    )
    .bind(prod)
    .bind(remote)
    .execute(&env.state.db)
    .await
    .unwrap();
    assert_eq!(retention::cleanup(&env.state, prod).await.unwrap(), 0);
    assert!(
        removals(&env.orders()).is_empty(),
        "rien pendant le deplacement"
    );
    // Deplacement termine, retrait de l'environnement en attente sur
    // l'ancien serveur.
    sqlx::query("UPDATE environments SET moving_from = NULL, move_started_at = NULL WHERE id = $1")
        .bind(prod)
        .execute(&env.state.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO environment_removals (environment_id, project_id, server_id, \
         purge_volumes, reason) VALUES ($1, $2, $3, false, 'moved')",
    )
    .bind(prod)
    .bind(p)
    .bind(env.server)
    .execute(&env.state.db)
    .await
    .unwrap();
    assert_eq!(retention::cleanup(&env.state, prod).await.unwrap(), 0);
    assert!(
        removals(&env.orders()).is_empty(),
        "couverts par RemoveEnvironment"
    );
    // Sans retrait en attente : plus gardes (pas sur le serveur de
    // l'environnement), retires de l'ancien serveur.
    sqlx::query("DELETE FROM environment_removals WHERE environment_id = $1")
        .bind(prod)
        .execute(&env.state.db)
        .await
        .unwrap();
    assert_eq!(retention::cleanup(&env.state, prod).await.unwrap(), 0);
    let mut sent = removals(&env.orders());
    sent.sort();
    let mut expected = ids.clone();
    expected.sort();
    assert_eq!(sent, expected);
    assert!(removals(&drain(&mut remote_rx)).is_empty());
    // Ancien serveur revoque avant l'accuse : nettoyes sans ordre.
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(env.server)
        .execute(&env.state.db)
        .await
        .unwrap();
    assert_eq!(retention::cleanup(&env.state, prod).await.unwrap(), 0);
    assert!(removals(&env.orders()).is_empty());
    for id in ids {
        assert!(cleaned(&env, id).await.is_some(), "{id}");
    }
}

// --- Tache 12 : reseaux des bases reliees --------------------------------

/// Base PostgreSQL `main` sur le serveur local (agent v8 en base), prete
/// (`running`), reliee a l'environnement `production` de `project`.
async fn linked_database(env: &Env, production: Uuid) -> Uuid {
    let id = linked_creating_database(env, production).await;
    set_database_state(env, id, "running").await;
    id
}

async fn set_database_state(env: &Env, id: Uuid, state: &str) {
    sqlx::query("UPDATE databases SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state)
        .execute(&env.state.db)
        .await
        .unwrap();
}

/// Comme [`linked_database`], base toute neuve (`creating`).
async fn linked_creating_database(env: &Env, production: Uuid) -> Uuid {
    use control_plane::domain::databases::{NewDatabase, link, store};
    sqlx::query("UPDATE servers SET proto_version = 8, last_seen_at = now() WHERE id = $1")
        .bind(env.server)
        .execute(&env.state.db)
        .await
        .unwrap();
    let actor: Uuid = sqlx::query_scalar("SELECT id FROM users LIMIT 1")
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    let mut tx = env.state.db.begin().await.unwrap();
    let id = store::create(
        &mut tx,
        &env.state.secrets,
        NewDatabase {
            name: "main",
            engine: shared::databases::Engine::Postgresql,
            version: "17",
            server: env.server,
            storage_gb: 10,
            auto_created: false,
            actor,
        },
    )
    .await
    .unwrap();
    link::link(
        &mut tx,
        &env.state.secrets,
        id,
        production,
        None,
        false,
        actor,
        0.0,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn deploy_spec_carries_the_database_networks() {
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    let db = linked_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    env.build_ok(id).await;
    let orders = env.orders();
    let spec = orders
        .iter()
        .find_map(|o| match o {
            ControlToAgent::Deploy(spec) => Some(spec),
            _ => None,
        })
        .expect("ordre Deploy");
    assert_eq!(spec.database_networks, vec![shared::ids::DatabaseId(db)]);
    assert!(
        spec.env.iter().any(|v| v.key == "DATABASE_URL"),
        "variable geree absente du Deploy"
    );
}

#[tokio::test]
async fn outdated_agent_is_refused_for_a_linked_environment() {
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    linked_database(&env, production).await;

    // Agent v7 connecte : le geste manuel est refuse, avec sa raison.
    env.agent = env
        .state
        .agents
        .attach_channel_as(ServerId(env.server), 7, None);
    let dev = login(&env.state, "developer").await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        &format!("/api/projects/{project}/deployments"),
        Some(json!({ "environment": "production" })),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "agent_outdated");

    // Agent a jour a la demande, puis v7 avant l'envoi du Deploy : echec
    // explique, jamais d'ordre envoye.
    env.agent = env.state.agents.attach_channel(ServerId(env.server));
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    env.agent = env
        .state
        .agents
        .attach_channel_as(ServerId(env.server), 7, None);
    env.build_ok(id).await;
    assert!(deploys(&env.orders()).is_empty());
    assert_eq!(env.status(id).await, "failed");
    let error: String = sqlx::query_scalar("SELECT error FROM deployments WHERE id = $1")
        .bind(id)
        .fetch_one(&env.state.db)
        .await
        .unwrap();
    assert_eq!(error, orchestrator::AGENT_OUTDATED_FOR_DATABASES);
}

// --- Tache 13 : un deploiement attend sa base -----------------------------

fn database_status(id: Uuid, state: proto::DatabaseState) -> AgentToControl {
    AgentToControl::DatabaseStatus(proto::DatabaseStatus {
        database_id: shared::ids::DatabaseId(id),
        state,
        replicas: Vec::new(),
        used_bytes: None,
        connections: None,
    })
}

async fn deployment_error(env: &Env, id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT error FROM deployments WHERE id = $1")
        .bind(id)
        .fetch_one(&env.state.db)
        .await
        .unwrap()
}

/// Taches d'avancement de `environment` en file, echeance comprise.
async fn delayed_advances(env: &Env, environment: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'deploy' AND status = 'queued' \
         AND payload = $1::jsonb",
    )
    .bind(json!({ "environment_id": environment }).to_string())
    .fetch_one(&env.state.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn deploy_waits_for_a_creating_database() {
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    linked_creating_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert!(
        builds(&env.orders()).is_empty(),
        "aucun build avant la base"
    );
    assert_eq!(env.status(id).await, "queued");
    // Reprise differee, une seule meme apres plusieurs passages.
    assert_eq!(delayed_advances(&env, production).await, 1);
    env.advance_clock(Duration::from_secs(
        databases::readiness::READY_RECHECK_SECS as u64 + 1,
    ));
    env.run_jobs().await;
    assert!(builds(&env.orders()).is_empty());
    assert_eq!(env.status(id).await, "queued");
    assert_eq!(delayed_advances(&env, production).await, 1);
}

#[tokio::test]
async fn deploy_starts_when_the_database_becomes_ready() {
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    let db = linked_creating_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert!(builds(&env.orders()).is_empty());

    // Rapport `running` : reprise tout de suite, sans attendre l'echeance.
    env.agent_says(database_status(db, proto::DatabaseState::Running))
        .await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    assert_eq!(env.status(id).await, "running");
}

/// Tache 15 : projet cree avec `databases[]` (base creee et reliee par
/// l'API), premier deploiement en attente jusqu'au rapport `running`, puis
/// parti tout de suite.
#[tokio::test]
async fn first_deploy_waits_for_the_auto_created_database() {
    let mut env = Env::new().await;
    sqlx::query("UPDATE servers SET proto_version = 8, last_seen_at = now() WHERE id = $1")
        .bind(env.server)
        .execute(&env.state.db)
        .await
        .unwrap();
    let dev = login(&env.state, "developer").await;
    let r = send(
        &env.state,
        &dev,
        "POST",
        "/api/projects",
        Some(json!({
            "name": "web",
            "source": { "type": "image", "image": "ghcr.io/acme/app:1" },
            "databases": [{ "engine": "postgresql", "variable": "DATABASE_URL" }],
        })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let created = r.json();
    let project = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let db = Uuid::parse_str(created["databases"][0]["id"].as_str().unwrap()).unwrap();
    assert_eq!(created["databases"][0]["state"], "creating");
    assert_eq!(created["databases"][0]["auto_created"], true);

    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert!(
        builds(&env.orders()).is_empty(),
        "aucun build avant la base"
    );
    assert_eq!(env.status(id).await, "queued");

    env.agent_says(database_status(db, proto::DatabaseState::Running))
        .await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    assert_eq!(env.status(id).await, "running");
}

#[tokio::test]
async fn deploy_fails_when_the_database_failed() {
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    let db = linked_creating_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    let second = deploy(&env.state, project).await;
    env.run_jobs().await;

    env.agent_says(database_status(
        db,
        proto::DatabaseState::Failed {
            message: proto::database_messages::START_FAILED.into(),
        },
    ))
    .await;
    env.run_jobs().await;
    assert!(builds(&env.orders()).is_empty());
    for d in [id, second] {
        assert_eq!(env.status(d).await, "failed");
        assert_eq!(
            deployment_error(&env, d).await.as_deref(),
            Some("La base main n'a pas démarré : Démarrage de la base impossible.")
        );
    }
}

/// Message d'echec hors de la liste fixe du protocole : il n'entre pas dans
/// l'erreur du deploiement (revue Q13, M4).
#[tokio::test]
async fn unknown_agent_message_is_an_unknown_cause() {
    let env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    let db = linked_creating_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    env.agent_says(database_status(
        db,
        proto::DatabaseState::Failed {
            message: "sortie brute du moteur : FATAL role prod_main".into(),
        },
    ))
    .await;
    env.run_jobs().await;
    assert_eq!(env.status(id).await, "failed");
    assert_eq!(
        deployment_error(&env, id).await.as_deref(),
        Some("La base main n'a pas démarré : cause inconnue")
    );
}

/// La borne de 10 min part du retour en `creating` (base recreee par
/// l'agent), pas de la creation de la base (revue Q13, M1).
#[tokio::test]
async fn deadline_counts_from_the_return_to_creating() {
    let env = Env::new().await;
    let (_project, production) = image_project(&env.state, "web").await;
    let db = linked_creating_database(&env, production).await;
    env.agent_says(database_status(db, proto::DatabaseState::Running))
        .await;
    let start = jiff::Timestamp::try_from(env.state.clock.now()).unwrap();
    env.advance_clock(Duration::from_secs(20 * 60));
    env.agent_says(database_status(db, proto::DatabaseState::Creating))
        .await;
    let now = jiff::Timestamp::try_from(env.state.clock.now()).unwrap();
    let since: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM creating_since)::float8 FROM databases WHERE id = $1",
    )
    .bind(db)
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    let now_secs = now.as_microsecond() as f64 / 1e6;
    assert!((since - now_secs).abs() < 1.0, "{since} != {now_secs}");
    // Deploiement en file depuis le debut : il attend encore 10 min.
    let mut conn = env.state.db.acquire().await.unwrap();
    let waited = databases::readiness::readiness(&mut conn, production, start, now)
        .await
        .unwrap();
    let deadline = waited.expect("attente").expect("borne non depassee");
    let left = deadline.as_microsecond() - now.as_microsecond();
    assert!((599_000_000..=601_000_000).contains(&left), "{left}");
    // Un rapport `creating` de plus ne repousse pas la borne.
    drop(conn);
    env.advance_clock(Duration::from_secs(60));
    env.agent_says(database_status(db, proto::DatabaseState::Creating))
        .await;
    let again: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM creating_since)::float8 FROM databases WHERE id = $1",
    )
    .bind(db)
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    assert!((again - since).abs() < 1e-3);
}

/// Agent redescendu sous la v8 : les deploiements qui attendaient une base
/// `creating` echouent tout de suite, avec la raison (revue Q13, M5).
#[tokio::test]
async fn outdated_agent_fails_waiting_deploys_at_once() {
    let env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    linked_creating_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert_eq!(env.status(id).await, "queued");
    let _old = env
        .state
        .agents
        .attach_channel_as(shared::ids::ServerId(env.server), 7, None);
    env.agent_says(AgentToControl::State(proto::AgentState::default()))
        .await;
    env.run_jobs().await;
    assert_eq!(env.status(id).await, "failed");
    assert_eq!(
        deployment_error(&env, id).await.as_deref(),
        Some("La base main n'a pas démarré : Agent trop ancien : mettez à jour ce serveur.")
    );
}

/// La reprise differee tombe a la borne, pas 30 s apres (revue Q13, M2).
#[tokio::test]
async fn recheck_is_scheduled_no_later_than_the_deadline() {
    let env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    linked_creating_database(&env, production).await;
    deploy(&env.state, project).await;
    env.run_jobs().await;
    env.advance_clock(Duration::from_secs(590));
    env.run_jobs().await;
    let run_at: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM run_at)::float8 FROM jobs WHERE kind = 'deploy' \
         AND status = 'queued' AND payload = $1::jsonb",
    )
    .bind(json!({ "environment_id": production }).to_string())
    .fetch_one(&env.state.db)
    .await
    .unwrap();
    let now = env.state.clock.unix_secs();
    let ahead = run_at - now;
    assert!(ahead > 0.0 && ahead < 25.0, "reprise dans {ahead} s");
}

#[tokio::test]
async fn deploy_fails_after_ten_minutes_without_any_status() {
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    linked_creating_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;

    env.advance_clock(Duration::from_secs(9 * 60));
    env.run_jobs().await;
    assert_eq!(env.status(id).await, "queued");

    // Aucun rapport de l'agent : la reprise differee fait echouer.
    env.advance_clock(Duration::from_secs(2 * 60));
    env.run_jobs().await;
    assert!(builds(&env.orders()).is_empty());
    assert_eq!(env.status(id).await, "failed");
    assert_eq!(
        deployment_error(&env, id).await.as_deref(),
        Some("La base main n'est pas prête après 10 minutes.")
    );
    assert_eq!(delayed_advances(&env, production).await, 0);
}

#[tokio::test]
async fn failed_after_running_does_not_block_deploys() {
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    let db = linked_database(&env, production).await;
    env.agent_says(database_status(
        db,
        proto::DatabaseState::Failed {
            message: "arret inattendu".into(),
        },
    ))
    .await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
}

#[tokio::test]
async fn running_database_adds_no_delay() {
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    linked_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    assert_eq!(delayed_advances(&env, production).await, 0);
}

#[tokio::test]
async fn unlink_releases_a_waiting_deploy() {
    use control_plane::domain::databases::link;
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    let db = linked_creating_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    assert!(builds(&env.orders()).is_empty());

    let mut tx = env.state.db.begin().await.unwrap();
    link::unlink(&mut tx, db, 0.0).await.unwrap().expect("lien");
    tx.commit().await.unwrap();
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    env.build_ok(id).await;
    let orders = env.orders();
    let spec = orders
        .iter()
        .find_map(|o| match o {
            ControlToAgent::Deploy(spec) => Some(spec),
            _ => None,
        })
        .expect("ordre Deploy");
    assert!(spec.database_networks.is_empty());
}

#[tokio::test]
async fn deployment_env_contains_the_url() {
    use control_plane::domain::databases::store;
    let mut env = Env::new().await;
    let (project, production) = image_project(&env.state, "web").await;
    let db = linked_creating_database(&env, production).await;
    let id = deploy(&env.state, project).await;
    env.run_jobs().await;
    env.agent_says(database_status(db, proto::DatabaseState::Running))
        .await;
    env.run_jobs().await;
    assert_eq!(builds(&env.orders()), vec![id]);
    env.build_ok(id).await;
    let orders = env.orders();
    let spec = orders
        .iter()
        .find_map(|o| match o {
            ControlToAgent::Deploy(spec) => Some(spec),
            _ => None,
        })
        .expect("ordre Deploy");
    let mut conn = env.state.db.acquire().await.unwrap();
    let opened = store::open_secrets(&mut conn, &env.state.secrets, db)
        .await
        .unwrap();
    let expected = shared::databases::connection_url(
        shared::databases::Engine::Postgresql,
        "main",
        &opened.app,
        &shared::databases::host("main"),
    );
    let sent = spec
        .env
        .iter()
        .find(|v| v.key == "DATABASE_URL")
        .expect("variable geree absente du Deploy");
    assert!(
        sent.value.expose() == expected.as_str(),
        "URL de la base differente dans le Deploy"
    );
}
