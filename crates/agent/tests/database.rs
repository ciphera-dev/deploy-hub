//! Bases managees avec Docker simule : creation (ordre des appels, secrets
//! deposes avant le demarrage), PostgreSQL, invariant de lien (D9), retrait,
//! rapports bornes (I4) et refus des ordres hors limites (I2). Horloge de
//! tokio en pause : les delais (attente de la base prete) passent sans
//! attendre.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ciphera_agent::database::engines::{
    POSTGRES_ADMIN_FILE, POSTGRES_CAPS, POSTGRES_GID, POSTGRES_HBA, POSTGRES_INIT_FILE,
    POSTGRES_UID,
};
use ciphera_agent::database::{DatabaseConfig, Databases, messages, refusal, unsupported_op};
use ciphera_agent::docker::{
    COMPOSE_LABEL, COMPOSE_PROJECT_KEY, DATABASE_LABEL, DEPLOYMENT_LABEL, MANAGED_LABEL,
    PROJECT_LABEL, ROLE_LABEL, SecretFile, compose_project_name, create_body, database_bridge_name,
    database_container, database_network, database_volume, is_internal_network,
    network_create_request, secret_archive,
};
use ciphera_agent::ops::{OpKind, Operations};
use ciphera_agent::state::{DeploymentRecord, StateDb};
use ciphera_agent::transport::answered_when_invalid;
use common::{FakeDocker, TempPath};
use proto::{
    AgentToControl, ControlToAgent, DatabaseLink, DatabaseOpKind, DatabaseSpec, DatabaseState,
    DatabaseStatus, EnvValue, ImageRef, MAX_DATABASE_MESSAGE, RunningDeployment, codec,
};
use shared::databases::{Engine, image_for};
use shared::ids::{DatabaseId, DeploymentId, EnvironmentId, ProjectId, ServiceId};
use tokio::sync::mpsc;

// Mots de passe d'essai assembles a l'execution (aucun litteral).
static APP: LazyLock<String> = LazyLock::new(|| ["Appli", "Essai", "Base"].concat().repeat(3));
static ADMIN: LazyLock<String> = LazyLock::new(|| ["Admin", "Essai", "Base"].concat().repeat(3));
static REPL: LazyLock<String> = LazyLock::new(|| ["Repli", "Essai", "Base"].concat().repeat(3));

fn secrets() -> [&'static str; 3] {
    [APP.as_str(), ADMIN.as_str(), REPL.as_str()]
}

/// `hay` contient l'un des mots de passe d'essai (sans jamais l'afficher).
fn leaks(hay: &[u8]) -> bool {
    secrets()
        .iter()
        .any(|s| hay.windows(s.len()).any(|w| w == s.as_bytes()))
}

fn pg17() -> &'static str {
    image_for(Engine::Postgresql, "17").unwrap()
}

fn spec(link: Option<DatabaseLink>) -> DatabaseSpec {
    DatabaseSpec {
        database_id: DatabaseId::new(),
        engine: Engine::Postgresql,
        image: ImageRef(pg17().to_string()),
        name: "prod-main".into(),
        link,
        replicas: Vec::new(),
        app_password: EnvValue::new(APP.clone()),
        admin_password: EnvValue::new(ADMIN.clone()),
        replication_password: Some(EnvValue::new(REPL.clone())),
    }
}

struct Bench {
    docker: Arc<FakeDocker>,
    state: StateDb,
    ops: Operations,
    dbs: Arc<Databases<FakeDocker>>,
    path: TempPath,
}

fn bench() -> Bench {
    let path = TempPath::new("ciphera-agent-database");
    let state = StateDb::open(&path.0).unwrap();
    let docker = Arc::new(FakeDocker::default());
    let ops = Operations::default();
    let dbs = Arc::new(
        Databases::new(docker.clone(), state.clone(), ops.clone()).with_config(DatabaseConfig {
            ready_timeout: Duration::from_secs(180),
            ready_poll: Duration::from_secs(2),
            exec_timeout: Duration::from_secs(30),
        }),
    );
    Bench {
        docker,
        state,
        ops,
        dbs,
        path,
    }
}

/// Tout rapport emis passe les limites du protocole (I4).
fn check_reports(msgs: &[AgentToControl]) {
    for m in msgs {
        assert!(m.validate().is_ok(), "rapport hors limites");
        // Le Debug des rapports ne cite jamais un secret.
        assert!(
            !leaks(format!("{m:?}").as_bytes()),
            "secret dans un rapport"
        );
    }
}

async fn drain(mut rx: mpsc::Receiver<AgentToControl>) -> Vec<AgentToControl> {
    let mut out = Vec::new();
    while let Ok(m) = rx.try_recv() {
        out.push(m);
    }
    check_reports(&out);
    out
}

impl Bench {
    async fn ensure(&self, spec: &DatabaseSpec) -> Vec<AgentToControl> {
        let (tx, rx) = mpsc::channel(64);
        self.dbs.ensure(spec.clone(), &tx).await;
        drop(tx);
        drain(rx).await
    }

    async fn remove(&self, id: DatabaseId) -> Vec<AgentToControl> {
        let (tx, rx) = mpsc::channel(64);
        self.dbs.remove(id, &tx).await;
        drop(tx);
        drain(rx).await
    }

    fn primary(&self, id: DatabaseId) -> String {
        format!("id-{}", database_container(id, None))
    }

    /// Conteneur d'application rattache au reseau de la base.
    fn app(&self, cid: &str, labels: &[(&str, &str)], id: DatabaseId) {
        self.docker.add_container(cid, cid, labels, None);
        self.docker.attach(cid, &database_network(id));
    }

    /// Deploiement enregistre dans l'etat local pour `(project, env)`.
    fn record(&self, d: DeploymentId, project: ProjectId, env: EnvironmentId) {
        self.state
            .put_record(&DeploymentRecord {
                deployment: RunningDeployment {
                    deployment_id: d,
                    service_id: ServiceId::new(),
                    image: ImageRef("docker.io/library/nginx:alpine".into()),
                    healthy: true,
                    serving: true,
                    runs_as_root: false,
                },
                container: ciphera_agent::docker::ContainerId(format!("id-ciphera-d-{d}")),
                port: Some(8080),
                project: Some(project),
                environment: Some(env),
            })
            .unwrap();
    }
}

fn states(msgs: &[AgentToControl]) -> Vec<DatabaseState> {
    msgs.iter()
        .filter_map(|m| match m {
            AgentToControl::DatabaseStatus(s) => Some(s.state.clone()),
            _ => None,
        })
        .collect()
}

fn failed(message: &str) -> DatabaseState {
    DatabaseState::Failed {
        message: message.to_string(),
    }
}

// --- creation ---------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn ensure_pulls_creates_uploads_before_start() {
    let b = bench();
    let s = spec(None);
    let msgs = b.ensure(&s).await;
    assert_eq!(
        states(&msgs),
        [DatabaseState::Creating, DatabaseState::Running]
    );
    let id = s.database_id;
    let name = database_container(id, None);
    let cid = b.primary(id);
    let calls: Vec<String> = b
        .docker
        .calls()
        .into_iter()
        .filter(|c| !c.starts_with("endpoints:"))
        .collect();
    assert_eq!(
        calls,
        [
            format!("network:{}", database_network(id)),
            format!("pull:{}", pg17()),
            format!("volume:{}", database_volume(id, None)),
            format!("create:{name}"),
            format!("upload:{cid}"),
            format!("start:{cid}"),
            format!("exec:{cid}:pg_isready"),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn postgres_init_script_has_verifiers_not_passwords() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    let uploads = b.docker.uploads.lock().unwrap().clone();
    assert_eq!(uploads.len(), 1);
    let files: HashMap<String, common::UploadedFile> = uploads[0]
        .1
        .iter()
        .map(|f| (f.path.clone(), f.clone()))
        .collect();
    assert_eq!(files.len(), 2);
    let admin = &files[POSTGRES_ADMIN_FILE];
    assert!(
        admin.content == ADMIN.as_bytes(),
        "mot de passe administration"
    );
    let init = &files[POSTGRES_INIT_FILE];
    for f in [admin, init] {
        assert_eq!((f.uid, f.gid), (POSTGRES_UID, POSTGRES_GID));
    }
    assert!(
        !leaks(&init.content),
        "mot de passe en clair dans le script"
    );
    let script = String::from_utf8(init.content.clone()).unwrap();
    assert_eq!(script.matches("PASSWORD 'SCRAM-SHA-256$4096:").count(), 2);
    assert!(script.contains("CREATE ROLE \"prod_main\" LOGIN PASSWORD 'SCRAM-SHA-256$"));
    assert!(script.contains("CREATE DATABASE \"prod_main\" OWNER \"prod_main\";"));
    assert!(
        script.contains("CREATE ROLE \"ciphera_replication\" LOGIN REPLICATION PASSWORD 'SCRAM")
    );
    // pg_hba.conf entier, au contenu fixe et dans l'ordre.
    assert!(script.contains(&format!(
        "cat > \"$PGDATA/pg_hba.conf\" <<'CIPHERA_HBA'\n{POSTGRES_HBA}CIPHERA_HBA\n"
    )));
    assert_eq!(
        POSTGRES_HBA.lines().collect::<Vec<_>>(),
        [
            "local all all trust",
            "host all ciphera_admin all reject",
            "host replication ciphera_replication samenet scram-sha-256",
            "host all all all scram-sha-256",
        ]
    );
    // Heredocs sans interpolation du shell.
    assert!(script.contains("docker_process_sql <<'CIPHERA_SQL'\n"));
}

#[test]
fn secret_archive_is_0400_owned_by_the_engine_account() {
    let files = vec![
        SecretFile {
            path: POSTGRES_ADMIN_FILE,
            uid: POSTGRES_UID,
            gid: POSTGRES_GID,
            content: zeroize::Zeroizing::new(ADMIN.as_bytes().to_vec()),
        },
        SecretFile {
            path: POSTGRES_INIT_FILE,
            uid: POSTGRES_UID,
            gid: POSTGRES_GID,
            content: zeroize::Zeroizing::new(b"echo\n".to_vec()),
        },
    ];
    let archive = secret_archive(&files);
    assert_eq!(archive.len() % 512, 0);
    let mut ar = tar::Archive::new(archive.as_slice());
    let mut seen = Vec::new();
    for entry in ar.entries().unwrap() {
        let entry = entry.unwrap();
        let h = entry.header();
        let path = entry
            .path()
            .unwrap()
            .to_string_lossy()
            .trim_end_matches('/')
            .to_string();
        seen.push((
            path,
            h.entry_type(),
            h.mode().unwrap(),
            h.uid().unwrap(),
            h.gid().unwrap(),
        ));
    }
    assert_eq!(
        seen,
        [
            (
                "run/ciphera".to_string(),
                tar::EntryType::Directory,
                0o500,
                999,
                999
            ),
            (
                POSTGRES_ADMIN_FILE.to_string(),
                tar::EntryType::Regular,
                0o400,
                999,
                999
            ),
            (
                POSTGRES_INIT_FILE.to_string(),
                tar::EntryType::Regular,
                0o400,
                999,
                999
            ),
        ]
    );
    // Le Debug d'un fichier secret ne montre pas son contenu.
    assert!(!leaks(format!("{:?}", files[0]).as_bytes()));
}

#[tokio::test(start_paused = true)]
async fn secrets_never_in_env_cmd_or_labels() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    let created = b.docker.created.lock().unwrap().clone();
    assert_eq!(created.len(), 1);
    let c = &created[0];
    let body = serde_json::to_string(&create_body(c)).unwrap();
    assert!(
        !leaks(body.as_bytes()),
        "secret dans la requete de creation"
    );
    assert!(!leaks(format!("{c:?}").as_bytes()));
    let env: Vec<String> = c.env().iter().map(|(k, v)| format!("{k}={v}")).collect();
    assert_eq!(
        env,
        [
            "POSTGRES_USER=ciphera_admin",
            "POSTGRES_PASSWORD_FILE=/run/ciphera/admin_password"
        ]
    );
    for call in b.docker.execs.lock().unwrap().iter() {
        assert!(
            !leaks(call.argv.join(" ").as_bytes()),
            "secret dans un argv"
        );
        assert!(!leaks(&call.stdin), "secret sur l'entree d'un exec");
        // Jamais un shell : argv fixe, sans interpretation.
        assert!(!["sh", "bash", "dash"].contains(&call.argv[0].as_str()));
    }
    // Les etiquettes de Docker (simule) non plus.
    let labels = b
        .docker
        .container(&b.primary(s.database_id))
        .unwrap()
        .labels;
    assert!(!leaks(format!("{labels:?}").as_bytes()));
}

#[tokio::test(start_paused = true)]
async fn database_container_never_has_the_project_label() {
    let b = bench();
    let project = ProjectId::new();
    let s = spec(Some(DatabaseLink {
        project_id: project,
        environment_id: EnvironmentId::new(),
    }));
    b.ensure(&s).await;
    let created = b.docker.created.lock().unwrap().clone();
    let body = create_body(&created[0]);
    let labels = body.labels.unwrap();
    assert_eq!(labels[PROJECT_LABEL], "");
    assert_eq!(labels[DEPLOYMENT_LABEL], "");
    assert_eq!(labels[COMPOSE_LABEL], "");
    assert_eq!(labels[ROLE_LABEL], "database");
    assert_eq!(labels[DATABASE_LABEL], s.database_id.to_string());
    assert_eq!(labels[MANAGED_LABEL], "true");
    // Un retrait du projet lie (etiquette du projet) ne la vise jamais.
    let listed = ciphera_agent::docker::DockerOps::list_managed(
        b.docker.as_ref(),
        &[(PROJECT_LABEL, project.to_string().as_str())],
    )
    .await
    .unwrap();
    assert!(listed.is_empty());
}

#[tokio::test(start_paused = true)]
async fn database_is_only_on_its_internal_network() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    let id = s.database_id;
    let net = database_network(id);
    let created = b.docker.created.lock().unwrap().clone();
    let c = &created[0];
    assert_eq!(c.network(), net);
    assert!(is_internal_network(&net));
    let req = network_create_request(&net);
    assert_eq!(req.internal, Some(true));
    assert_eq!(
        req.options.unwrap()["com.docker.network.bridge.name"],
        database_bridge_name(id)
    );
    assert!(database_bridge_name(id).starts_with("cphd"));
    assert_eq!(database_bridge_name(id).len(), 14);
    let body = create_body(c);
    let host = body.host_config.unwrap();
    assert_eq!(host.network_mode.as_deref(), Some(net.as_str()));
    assert_eq!(host.publish_all_ports, Some(false));
    assert!(host.port_bindings.is_none());
    assert!(body.exposed_ports.is_none());
    assert_eq!(host.cap_drop, Some(vec!["ALL".to_string()]));
    assert_eq!(
        host.cap_add,
        Some(POSTGRES_CAPS.iter().map(|c| c.to_string()).collect())
    );
    assert_eq!(
        host.security_opt,
        Some(vec!["no-new-privileges:true".to_string()])
    );
    assert_eq!(host.pids_limit, Some(ciphera_agent::docker::APP_PIDS_LIMIT));
    assert!(host.memory.is_some() && host.nano_cpus.is_some());
    assert!(host.privileged.is_none() || host.privileged == Some(false));
    let mounts = host.mounts.unwrap();
    assert_eq!(mounts.len(), 1);
    assert_eq!(
        mounts[0].source.as_deref(),
        Some(database_volume(id, None).as_str())
    );
    assert_eq!(
        mounts[0].target.as_deref(),
        Some("/var/lib/postgresql/data")
    );
    assert!(host.binds.is_none());
    let endpoints = body.networking_config.unwrap().endpoints_config.unwrap();
    assert_eq!(endpoints.len(), 1);
    assert_eq!(
        endpoints[&net].aliases,
        Some(vec!["prod-main.db.internal".to_string()])
    );
    // Dans le faux Docker : rattache a ce seul reseau.
    assert_eq!(b.docker.attached_to(&net), [b.primary(id)]);
}

#[tokio::test(start_paused = true)]
async fn image_outside_catalog_fails() {
    let b = bench();
    let mut s = spec(None);
    s.image = ImageRef("docker.io/library/postgres:17".into());
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs), [failed(messages::IMAGE_OUTSIDE_CATALOG)]);
    // Image du catalogue, mais d'un autre moteur : refusee aussi.
    let mut s = spec(None);
    s.image = ImageRef(image_for(Engine::Redis, "8").unwrap().into());
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs), [failed(messages::IMAGE_OUTSIDE_CATALOG)]);
    assert!(
        b.docker
            .calls()
            .iter()
            .all(|c| !c.starts_with("pull:") && !c.starts_with("create:"))
    );
}

#[tokio::test(start_paused = true)]
async fn other_engines_are_refused_with_a_fixed_message() {
    let b = bench();
    let mut s = spec(None);
    s.engine = Engine::Mysql;
    s.image = ImageRef(image_for(Engine::Mysql, "8.4").unwrap().into());
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs), [failed(messages::UNSUPPORTED_ENGINE)]);
    assert!(b.docker.created.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn pull_failure_is_reported_with_a_fixed_message() {
    let b = bench();
    b.docker
        .fail_pull
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let msgs = b.ensure(&spec(None)).await;
    assert_eq!(
        states(&msgs),
        [DatabaseState::Creating, failed(messages::IMAGE_NOT_FOUND)]
    );
    assert!(b.docker.created.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn upload_failure_removes_the_container() {
    let b = bench();
    b.docker
        .fail_upload
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let s = spec(None);
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs).last(), Some(&failed(messages::START_FAILED)));
    // Jamais un conteneur sans ses secrets.
    assert!(b.docker.container(&b.primary(s.database_id)).is_none());
    assert!(
        !b.docker
            .calls()
            .contains(&format!("start:{}", b.primary(s.database_id)))
    );
}

#[tokio::test(start_paused = true)]
async fn base_never_ready_fails_after_three_minutes() {
    let b = bench();
    *b.docker.exec_exit.lock().unwrap() = 2;
    let started = tokio::time::Instant::now();
    let msgs = b.ensure(&spec(None)).await;
    assert_eq!(states(&msgs).last(), Some(&failed(messages::NOT_READY)));
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(180) && waited < Duration::from_secs(190),
        "{waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn same_spec_is_idempotent() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs), [DatabaseState::Running]);
    let calls = b.docker.calls();
    assert_eq!(calls.iter().filter(|c| c.starts_with("create:")).count(), 1);
    assert_eq!(calls.iter().filter(|c| c.starts_with("pull:")).count(), 1);
    assert_eq!(calls.iter().filter(|c| c.starts_with("upload:")).count(), 1);
}

#[tokio::test(start_paused = true)]
async fn stopped_container_gets_its_secrets_again_before_start() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    let cid = b.primary(s.database_id);
    b.docker.set_running(&cid, false);
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs), [DatabaseState::Running]);
    let calls = b.docker.calls();
    let upload = calls
        .iter()
        .rposition(|c| *c == format!("upload:{cid}"))
        .unwrap();
    let start = calls
        .iter()
        .rposition(|c| *c == format!("start:{cid}"))
        .unwrap();
    assert!(upload < start);
    assert_eq!(calls.iter().filter(|c| c.starts_with("create:")).count(), 1);
}

#[tokio::test(start_paused = true)]
async fn concurrent_ensure_creates_once() {
    let b = bench();
    *b.docker.pull_delay.lock().unwrap() = Duration::from_secs(5);
    let s = spec(None);
    let (tx, rx) = mpsc::channel(64);
    let (d1, d2) = (b.dbs.clone(), b.dbs.clone());
    let (s1, s2) = (s.clone(), s.clone());
    let (t1, t2) = (tx.clone(), tx.clone());
    let one = tokio::spawn(async move { d1.ensure(s1, &t1).await });
    let two = tokio::spawn(async move { d2.ensure(s2, &t2).await });
    one.await.unwrap();
    two.await.unwrap();
    drop(tx);
    let msgs = drain(rx).await;
    assert_eq!(states(&msgs).last(), Some(&DatabaseState::Running));
    let calls = b.docker.calls();
    assert_eq!(calls.iter().filter(|c| c.starts_with("create:")).count(), 1);
    assert_eq!(calls.iter().filter(|c| c.starts_with("pull:")).count(), 1);
}

/// I5 : un second `ensure` identique arrive pendant le tirage du premier ;
/// il est fusionne (aucun second passage, aucun second rapport).
#[tokio::test(start_paused = true)]
async fn identical_ensure_during_a_pull_is_merged() {
    let b = bench();
    *b.docker.pull_delay.lock().unwrap() = Duration::from_secs(5);
    let s = spec(None);
    let (tx, rx) = mpsc::channel(64);
    let (d1, s1, t1) = (b.dbs.clone(), s.clone(), tx.clone());
    let one = tokio::spawn(async move { d1.ensure(s1, &t1).await });
    // Le premier est dans son tirage.
    while !b.docker.calls().iter().any(|c| c.starts_with("pull:")) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    b.dbs.ensure(s.clone(), &tx).await;
    one.await.unwrap();
    drop(tx);
    let msgs = drain(rx).await;
    assert_eq!(
        states(&msgs),
        [DatabaseState::Creating, DatabaseState::Running]
    );
    let calls = b.docker.calls();
    assert_eq!(
        calls.iter().filter(|c| c.starts_with("endpoints:")).count(),
        1
    );
    assert_eq!(calls.iter().filter(|c| c.starts_with("exec:")).count(), 1);
    // Une spec differente, elle, n'est pas fusionnee.
    let mut other = s.clone();
    other.link = Some(proto::DatabaseLink {
        project_id: ProjectId::new(),
        environment_id: EnvironmentId::new(),
    });
    let msgs = b.ensure(&other).await;
    assert_eq!(states(&msgs), [DatabaseState::Running]);
}

#[tokio::test(start_paused = true)]
async fn new_image_recreates_on_the_same_volume_and_reuploads() {
    let b = bench();
    let mut s = spec(None);
    b.ensure(&s).await;
    let id = s.database_id;
    let cid = b.primary(id);
    s.image = ImageRef(image_for(Engine::Postgresql, "16").unwrap().into());
    let msgs = b.ensure(&s).await;
    assert_eq!(
        states(&msgs),
        [DatabaseState::Creating, DatabaseState::Running]
    );
    let calls = b.docker.calls();
    let removed = calls
        .iter()
        .position(|c| *c == format!("remove:{cid}"))
        .expect("ancien conteneur retire");
    let created = calls
        .iter()
        .rposition(|c| c.starts_with("create:"))
        .unwrap();
    assert!(removed < created);
    // Retrait sans ses volumes : les donnees restent.
    assert!(!calls.contains(&format!("remove-v:{cid}")));
    let made = b.docker.created.lock().unwrap().clone();
    assert_eq!(made.len(), 2);
    assert_eq!(made[1].image(), s.image.0);
    assert_eq!(b.docker.uploads.lock().unwrap().len(), 2);
    assert_eq!(
        calls
            .iter()
            .filter(|c| **c == format!("volume:{}", database_volume(id, None)))
            .count(),
        2
    );
    assert!(b.docker.volume_names().contains(&database_volume(id, None)));
}

// --- invariant de lien (D9) -------------------------------------------------

#[tokio::test(start_paused = true)]
async fn foreign_endpoints_are_detached() {
    let b = bench();
    let project = ProjectId::new();
    let (env_a, env_b) = (EnvironmentId::new(), EnvironmentId::new());
    let s = spec(Some(DatabaseLink {
        project_id: project,
        environment_id: env_a,
    }));
    let id = s.database_id;
    let (d_a, d_b) = (DeploymentId::new(), DeploymentId::new());
    b.record(d_a, project, env_a);
    b.record(d_b, project, env_b);
    let p = project.to_string();
    let (la, lb) = (d_a.to_string(), d_b.to_string());
    b.app(
        "app-a",
        &[(PROJECT_LABEL, p.as_str()), (DEPLOYMENT_LABEL, la.as_str())],
        id,
    );
    b.app(
        "app-b",
        &[(PROJECT_LABEL, p.as_str()), (DEPLOYMENT_LABEL, lb.as_str())],
        id,
    );
    // Conteneur sans etiquette (cree hors de Ciphera) : inconnu du faux.
    b.docker.attach("intrus", &database_network(id));
    b.ensure(&s).await;
    let calls = b.docker.calls();
    let net = database_network(id);
    assert!(calls.contains(&format!("disconnect:{net}:app-b")));
    assert!(calls.contains(&format!("disconnect:{net}:intrus")));
    assert!(!calls.contains(&format!("disconnect:{net}:app-a")));
    let mut want = vec!["app-a".to_string(), b.primary(id)];
    want.sort();
    assert_eq!(b.docker.attached_to(&net), want);
}

#[tokio::test(start_paused = true)]
async fn same_labels_in_another_project_are_detached() {
    let b = bench();
    let (project, other) = (ProjectId::new(), ProjectId::new());
    let env = EnvironmentId::new();
    let s = spec(Some(DatabaseLink {
        project_id: project,
        environment_id: env,
    }));
    let id = s.database_id;
    let d = DeploymentId::new();
    b.record(d, project, env);
    // Deploiement du bon environnement, mais conteneur etiquete d'un autre
    // projet : detache.
    let (o, ld) = (other.to_string(), d.to_string());
    b.app(
        "app-x",
        &[(PROJECT_LABEL, o.as_str()), (DEPLOYMENT_LABEL, ld.as_str())],
        id,
    );
    // Se faire passer pour la base (etiquettes sans le bon nom) : detache.
    let lid = id.to_string();
    b.app(
        "faux-db",
        &[(ROLE_LABEL, "database"), (DATABASE_LABEL, lid.as_str())],
        id,
    );
    b.ensure(&s).await;
    let net = database_network(id);
    assert_eq!(b.docker.attached_to(&net), [b.primary(id)]);
}

#[tokio::test(start_paused = true)]
async fn unlinked_spec_detaches_every_app_container() {
    let b = bench();
    let project = ProjectId::new();
    let env = EnvironmentId::new();
    let mut s = spec(Some(DatabaseLink {
        project_id: project,
        environment_id: env,
    }));
    let id = s.database_id;
    let d = DeploymentId::new();
    b.record(d, project, env);
    let (p, ld) = (project.to_string(), d.to_string());
    b.app(
        "app-a",
        &[(PROJECT_LABEL, p.as_str()), (DEPLOYMENT_LABEL, ld.as_str())],
        id,
    );
    b.ensure(&s).await;
    assert!(
        b.docker
            .attached_to(&database_network(id))
            .contains(&"app-a".to_string())
    );
    // Delien : un `EnsureDatabase` sans lien detache tout, base deja prete.
    s.link = None;
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs), [DatabaseState::Running]);
    assert_eq!(b.docker.attached_to(&database_network(id)), [b.primary(id)]);
}

#[tokio::test(start_paused = true)]
async fn ensure_during_a_deploy_keeps_the_new_container() {
    let b = bench();
    let project = ProjectId::new();
    let env = EnvironmentId::new();
    let s = spec(Some(DatabaseLink {
        project_id: project,
        environment_id: env,
    }));
    let id = s.database_id;
    // Deploiement en cours (R1) : conteneur cree, pas encore enregistre.
    let d = DeploymentId::new();
    let (release, wait) = tokio::sync::oneshot::channel::<()>();
    b.ops
        .spawn_scoped(
            d,
            OpKind::Deploy,
            Some(project),
            Some(env),
            |_| async move {
                let _ = wait.await;
            },
        )
        .ok()
        .unwrap();
    // Deploiement en cours d'un autre environnement : pas garde.
    let other = DeploymentId::new();
    let (release_other, wait_other) = tokio::sync::oneshot::channel::<()>();
    b.ops
        .spawn_scoped(
            other,
            OpKind::Deploy,
            Some(project),
            Some(EnvironmentId::new()),
            |_| async move {
                let _ = wait_other.await;
            },
        )
        .ok()
        .unwrap();
    let (p, ld, lo) = (project.to_string(), d.to_string(), other.to_string());
    b.app(
        "nouveau",
        &[(PROJECT_LABEL, p.as_str()), (DEPLOYMENT_LABEL, ld.as_str())],
        id,
    );
    b.app(
        "autre-env",
        &[(PROJECT_LABEL, p.as_str()), (DEPLOYMENT_LABEL, lo.as_str())],
        id,
    );
    b.ensure(&s).await;
    let mut want = vec!["nouveau".to_string(), b.primary(id)];
    want.sort();
    assert_eq!(b.docker.attached_to(&database_network(id)), want);
    let _ = release.send(());
    let _ = release_other.send(());
}

#[tokio::test(start_paused = true)]
async fn exposed_compose_service_is_kept_by_the_invariant() {
    let b = bench();
    let project = ProjectId::new();
    let (env, other_env) = (EnvironmentId::new(), EnvironmentId::new());
    let s = spec(Some(DatabaseLink {
        project_id: project,
        environment_id: env,
    }));
    let id = s.database_id;
    let p = project.to_string();
    let stable = compose_project_name(project, env);
    let stable_other = compose_project_name(project, other_env);
    // Service expose : projet Compose `ciphera-d-<deploiement>`, ni
    // enregistre ni en cours (bascule deja faite, etat relu plus tard).
    let d = DeploymentId::new();
    let (ld, exposed_project) = (d.to_string(), format!("ciphera-d-{d}"));
    b.app(
        "expose",
        &[
            (PROJECT_LABEL, p.as_str()),
            (DEPLOYMENT_LABEL, ld.as_str()),
            (COMPOSE_LABEL, stable.as_str()),
            (COMPOSE_PROJECT_KEY, exposed_project.as_str()),
        ],
        id,
    );
    // Service non expose du projet Compose stable.
    b.app(
        "worker",
        &[
            (PROJECT_LABEL, p.as_str()),
            (DEPLOYMENT_LABEL, ""),
            (COMPOSE_LABEL, stable.as_str()),
            (COMPOSE_PROJECT_KEY, stable.as_str()),
        ],
        id,
    );
    // Service de l'ensemble d'un autre environnement : detache.
    b.app(
        "worker-staging",
        &[
            (PROJECT_LABEL, p.as_str()),
            (DEPLOYMENT_LABEL, ""),
            (COMPOSE_LABEL, stable_other.as_str()),
            (COMPOSE_PROJECT_KEY, stable_other.as_str()),
        ],
        id,
    );
    b.ensure(&s).await;
    let mut want = vec!["expose".to_string(), "worker".to_string(), b.primary(id)];
    want.sort();
    assert_eq!(b.docker.attached_to(&database_network(id)), want);
}

#[tokio::test(start_paused = true)]
async fn unreadable_network_fails_with_a_fixed_message() {
    let b = bench();
    b.docker
        .fail_endpoints
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let msgs = b.ensure(&spec(None)).await;
    assert_eq!(states(&msgs), [failed(messages::NETWORK_FAILED)]);
    assert!(b.docker.created.lock().unwrap().is_empty());
}

// --- retrait -----------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn remove_deletes_container_volume_network_and_acks() {
    let b = bench();
    let s = spec(None);
    let id = s.database_id;
    b.ensure(&s).await;
    assert_eq!(b.state.databases().unwrap().len(), 1);
    let msgs = b.remove(id).await;
    assert_eq!(msgs, [AgentToControl::DatabaseRemoved { database_id: id }]);
    assert!(b.docker.container(&b.primary(id)).is_none());
    assert!(!b.docker.volume_names().contains(&database_volume(id, None)));
    assert!(!b.docker.has_network(&database_network(id)));
    assert!(b.state.databases().unwrap().is_empty());
    let calls = b.docker.calls();
    assert!(calls.contains(&format!("remove-v:{}", b.primary(id))));
    assert!(calls.contains(&format!("rmvolume:{}", database_volume(id, None))));
    // Plus aucun rapport de cette base.
    assert!(b.dbs.statuses().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn remove_of_a_linked_database_detaches_apps_and_acks() {
    let b = bench();
    let project = ProjectId::new();
    let env = EnvironmentId::new();
    let s = spec(Some(DatabaseLink {
        project_id: project,
        environment_id: env,
    }));
    let id = s.database_id;
    let d = DeploymentId::new();
    b.record(d, project, env);
    let (p, ld) = (project.to_string(), d.to_string());
    b.app(
        "app-a",
        &[(PROJECT_LABEL, p.as_str()), (DEPLOYMENT_LABEL, ld.as_str())],
        id,
    );
    b.ensure(&s).await;
    let msgs = b.remove(id).await;
    assert_eq!(msgs, [AgentToControl::DatabaseRemoved { database_id: id }]);
    let net = database_network(id);
    let calls = b.docker.calls();
    let detached = calls
        .iter()
        .position(|c| *c == format!("disconnect:{net}:app-a"))
        .expect("application detachee");
    let removed = calls
        .iter()
        .position(|c| *c == format!("rmnet:{net}"))
        .unwrap();
    assert!(detached < removed);
    assert!(!b.docker.has_network(&net));
    // L'application elle-meme reste.
    assert!(b.docker.container("app-a").is_some());
}

#[tokio::test(start_paused = true)]
async fn remove_failure_is_not_acknowledged() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    b.docker
        .fail_remove
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let msgs = b.remove(s.database_id).await;
    assert!(msgs.is_empty());
    assert_eq!(b.state.databases().unwrap().len(), 1);
}

/// Revue Q09 I1 : un `EnsureDatabase` arrive apres le retrait (ordres
/// executes chacun dans leur tache) ne recree rien.
#[tokio::test(start_paused = true)]
async fn late_ensure_after_remove_recreates_nothing() {
    let b = bench();
    let s = spec(None);
    let id = s.database_id;
    b.ensure(&s).await;
    b.remove(id).await;
    let created = b.docker.created.lock().unwrap().len();
    let msgs = b.ensure(&s).await;
    assert!(msgs.is_empty(), "aucun rapport d'une base retiree");
    assert_eq!(b.docker.created.lock().unwrap().len(), created);
    assert!(b.docker.container(&b.primary(id)).is_none());
    assert!(!b.docker.has_network(&database_network(id)));
    assert!(b.state.databases().unwrap().is_empty());
    assert!(b.dbs.statuses().await.is_empty());
    // Un retrait rejoue est toujours accuse.
    assert_eq!(
        b.remove(id).await,
        [AgentToControl::DatabaseRemoved { database_id: id }]
    );
}

/// Un `ensure` qui attend le verrou pendant le retrait ne recree rien.
#[tokio::test(start_paused = true)]
async fn ensure_racing_a_remove_recreates_nothing() {
    let b = bench();
    let s = spec(None);
    let id = s.database_id;
    b.ensure(&s).await;
    let mut late = s.clone();
    late.link = Some(DatabaseLink {
        project_id: ProjectId::new(),
        environment_id: EnvironmentId::new(),
    });
    let (removed, ensured) = tokio::join!(b.remove(id), b.ensure(&late));
    assert_eq!(
        removed,
        [AgentToControl::DatabaseRemoved { database_id: id }]
    );
    assert!(
        !ensured
            .iter()
            .any(|m| matches!(m, AgentToControl::DatabaseStatus(_))),
        "aucun rapport apres le retrait"
    );
    assert!(b.docker.container(&b.primary(id)).is_none());
    assert!(!b.docker.has_network(&database_network(id)));
    assert!(b.state.databases().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn remove_unknown_database_acks() {
    let b = bench();
    let id = DatabaseId::new();
    let msgs = b.remove(id).await;
    assert_eq!(msgs, [AgentToControl::DatabaseRemoved { database_id: id }]);
}

// --- etat local, rapports, mesures ------------------------------------------

#[tokio::test(start_paused = true)]
async fn state_db_has_no_password() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    let records = b.state.databases().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].database_id, s.database_id);
    assert_eq!(records[0].engine, Engine::Postgresql);
    assert_eq!(records[0].image, pg17());
    for suffix in ["", "-wal"] {
        let mut p = b.path.0.clone().into_os_string();
        p.push(suffix);
        if let Ok(bytes) = std::fs::read(&p) {
            assert!(!leaks(&bytes), "secret dans l'etat local ({suffix})");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn reports_only_cite_the_replicas_of_the_spec() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1, 2, 3];
    let msgs = b.ensure(&s).await;
    let Some(AgentToControl::DatabaseStatus(status)) = msgs.last() else {
        panic!("rapport attendu");
    };
    let indices: Vec<u8> = status.replicas.iter().map(|r| r.index).collect();
    assert_eq!(indices, [1, 2, 3]);
    for r in &status.replicas {
        assert_eq!(r.state, failed(messages::REPLICAS_UNSUPPORTED));
    }
}

#[test]
fn fixed_messages_fit_the_protocol() {
    for m in messages::ALL {
        assert!(!m.is_empty() && m.len() <= MAX_DATABASE_MESSAGE, "{m}");
        let status = AgentToControl::DatabaseStatus(DatabaseStatus {
            database_id: DatabaseId::new(),
            state: failed(m),
            replicas: Vec::new(),
            used_bytes: None,
            connections: None,
        });
        assert!(status.validate().is_ok());
    }
}

#[tokio::test(start_paused = true)]
async fn measures_report_connections_and_size() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    b.docker
        .exec_output
        .lock()
        .unwrap()
        .insert("psql".into(), b"3\n".to_vec());
    b.docker
        .exec_output
        .lock()
        .unwrap()
        .insert("du".into(), b"123456\t/var/lib/postgresql/data\n".to_vec());
    let (tx, rx) = mpsc::channel(64);
    b.dbs.measure(true, &tx).await;
    drop(tx);
    let msgs = drain(rx).await;
    let Some(AgentToControl::DatabaseStatus(status)) = msgs.last() else {
        panic!("rapport attendu");
    };
    assert_eq!(status.state, DatabaseState::Running);
    // La connexion de la mesure elle-meme n'est pas comptee.
    assert_eq!(status.connections, Some(2));
    assert_eq!(status.used_bytes, Some(123_456));
    let execs = b.docker.execs.lock().unwrap().clone();
    let du = execs.iter().find(|e| e.argv[0] == "du").unwrap();
    assert_eq!(du.argv, ["du", "-sb", "/var/lib/postgresql/data"]);
    assert_eq!(du.user, "postgres");
    // Requete de mesure dans l'argv (sans secret), jamais sur stdin.
    let psql = execs.iter().find(|e| e.argv[0] == "psql").unwrap();
    assert!(psql.stdin.is_empty());
    assert_eq!(psql.argv[psql.argv.len() - 2], "-c");
    // Sans la taille : elle garde sa derniere valeur.
    let (tx, rx) = mpsc::channel(64);
    b.dbs.measure(false, &tx).await;
    drop(tx);
    let msgs = drain(rx).await;
    let Some(AgentToControl::DatabaseStatus(status)) = msgs.last() else {
        panic!("rapport attendu");
    };
    assert_eq!(status.used_bytes, Some(123_456));
}

// --- ordres hors limites (I2) ------------------------------------------------

/// Ordre encode puis relu comme par le lien : `validate` echoue a la
/// reception, le transport le transmet quand meme, et l'agent y repond.
fn through_the_wire(msg: &ControlToAgent) -> ControlToAgent {
    let frame = codec::encode(msg).unwrap();
    codec::decode::<ControlToAgent>(&frame).unwrap()
}

#[test]
fn invalid_ensure_gets_a_failed_status() {
    let mut s = spec(None);
    s.app_password = EnvValue::new("x".repeat(8));
    let msg = through_the_wire(&ControlToAgent::EnsureDatabase(s.clone()));
    assert!(msg.validate().is_err());
    assert!(answered_when_invalid(&msg));
    let answer = refusal(&msg).expect("refus");
    assert!(answer.validate().is_ok());
    assert_eq!(
        answer,
        AgentToControl::DatabaseStatus(DatabaseStatus {
            database_id: s.database_id,
            state: failed(messages::INVALID_ORDER),
            replicas: Vec::new(),
            used_bytes: None,
            connections: None,
        })
    );
    // Nom hors forme ou replicas hors limites : meme refus.
    let mut bad = spec(None);
    bad.replicas = vec![4];
    let msg = ControlToAgent::EnsureDatabase(bad);
    assert!(matches!(
        refusal(&msg),
        Some(AgentToControl::DatabaseStatus(_))
    ));
    // Ordre valide : aucun refus.
    assert!(refusal(&ControlToAgent::EnsureDatabase(spec(None))).is_none());
}

#[test]
fn invalid_op_gets_ok_false() {
    let op_id = uuid::Uuid::new_v4();
    let database_id = DatabaseId::new();
    let msg = through_the_wire(&ControlToAgent::DatabaseOp {
        op_id,
        database_id,
        op: DatabaseOpKind::RotatePassword {
            password: EnvValue::new(format!("{}-", "a".repeat(32))),
        },
    });
    assert!(msg.validate().is_err());
    assert!(answered_when_invalid(&msg));
    let answer = refusal(&msg).expect("refus");
    assert!(answer.validate().is_ok());
    assert_eq!(
        answer,
        AgentToControl::DatabaseOpResult {
            op_id,
            database_id,
            ok: false,
            message: Some(messages::PASSWORD_REFUSED.to_string()),
        }
    );
    // Operation valide, pas encore prise en charge : `ok: false` aussi.
    let later = unsupported_op(op_id, database_id);
    assert!(later.validate().is_ok());
    assert!(matches!(
        later,
        AgentToControl::DatabaseOpResult { ok: false, .. }
    ));
    // Autres ordres : pas de refus des bases.
    assert!(!answered_when_invalid(&ControlToAgent::RequestState));
    assert!(answered_when_invalid(&ControlToAgent::ServerOp {
        op_id,
        op: proto::ServerOp::Reboot,
    }));
    assert!(refusal(&ControlToAgent::RemoveDatabase { database_id }).is_none());
}
