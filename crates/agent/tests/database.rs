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
    ADMIN_PASSWORD_FILE, APP_PASSWORD_FILE, LOST_SLOT_PREFIX, MARIADB_ADMIN_HASH_FILE,
    MARIADB_APP_HASH_FILE, MONGODB_CAPS, MONGODB_GID, MONGODB_INCOMPLETE_EXIT, MONGODB_INIT_FILE,
    MONGODB_UID, MONGOSH_CONF, MONGOSH_CONF_FILE, MYSQL_ADMIN_CNF, MYSQL_CAPS, MYSQL_GID,
    MYSQL_INIT_FILE, MYSQL_UID, POSTGRES_ADMIN_FILE, POSTGRES_CAPS, POSTGRES_GID, POSTGRES_HBA,
    POSTGRES_INIT_FILE, POSTGRES_PRIMARY_CMD, POSTGRES_ROTATE_ARGV, POSTGRES_SQL_READ_ARGV,
    POSTGRES_UID, REDIS_ACL_FILE, REDIS_CAPS, REDIS_CONF_FILE, REDIS_GID, REDIS_ROTATE_ARGV,
    REDIS_UID, REPLICA_BOOTSTRAP_LOG, REPLICA_ENTRYPOINT, REPLICA_PGDATA, REPLICA_PGPASS_FILE,
    REPLICA_READY, REPLICA_SCRIPT, REPLICA_SCRIPT_FILE, REPLICA_USER, connections, container_spec,
    data_dir, lost_slots, parse_connections, primary_upkeep, ready, replica_slot, replica_spec,
    rotate, size,
};
use ciphera_agent::database::{
    DatabaseConfig, Databases, Failure, message, messages, refusal, scram,
};
use ciphera_agent::docker::{
    COMPOSE_LABEL, COMPOSE_PROJECT_KEY, DATABASE_LABEL, DEPLOYMENT_LABEL, MANAGED_LABEL,
    PROJECT_LABEL, ROLE_LABEL, SecretFile, compose_project_name, create_body, database_bridge_name,
    database_container, database_network, database_volume, is_internal_network,
    network_create_request, secret_archive,
};
use ciphera_agent::ops::{OpKind, Operations};
use ciphera_agent::state::{DeploymentRecord, StateDb};
use ciphera_agent::transport::answered_when_invalid;
use common::{FakeDocker, Scripted, TempPath};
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
/// Mot de passe d'une rotation.
static NEW: LazyLock<String> = LazyLock::new(|| ["Neuf", "Essai", "Base"].concat().repeat(4));

fn secrets() -> [&'static str; 4] {
    [APP.as_str(), ADMIN.as_str(), REPL.as_str(), NEW.as_str()]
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

/// Spec d'un moteur, derniere version du catalogue ; compte replication
/// pour PostgreSQL seulement.
fn spec_for(engine: Engine) -> DatabaseSpec {
    let mut s = spec(None);
    s.engine = engine;
    s.image = ImageRef(engine.versions()[0].image.to_string());
    if engine != Engine::Postgresql {
        s.replication_password = None;
    }
    s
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
            // Entretien du primaire (pg_hba, slots), a chaque ordre.
            format!("exec:{cid}:psql"),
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
            "host all ciphera_replication all reject",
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
async fn every_engine_reaches_running() {
    for engine in Engine::ALL {
        let b = bench();
        let s = spec_for(engine);
        let msgs = b.ensure(&s).await;
        assert_eq!(
            states(&msgs),
            [DatabaseState::Creating, DatabaseState::Running],
            "{engine:?}"
        );
        let cid = b.primary(s.database_id);
        let calls = b.docker.calls();
        let upload = calls.iter().position(|c| *c == format!("upload:{cid}"));
        let start = calls.iter().position(|c| *c == format!("start:{cid}"));
        assert!(upload.is_some() && upload < start, "{engine:?}");
        let ready = ready(&s).unwrap();
        assert!(
            calls.contains(&format!("exec:{cid}:{}", ready.argv[0])),
            "{engine:?}"
        );
    }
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
    // Garde « prete » et entretien du primaire, une seule fois.
    assert_eq!(calls.iter().filter(|c| c.starts_with("exec:")).count(), 2);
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
        assert_eq!(r.state, DatabaseState::Running);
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
    let psql = execs
        .iter()
        .find(|e| e.argv[0] == "psql" && e.argv.contains(&"-c".to_string()))
        .unwrap();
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

// --- MySQL, MariaDB, MongoDB et Redis ------------------------------------------

/// Fichiers deposes dans le conteneur primaire, par chemin.
fn uploaded(b: &Bench) -> HashMap<String, common::UploadedFile> {
    let uploads = b.docker.uploads.lock().unwrap().clone();
    assert_eq!(uploads.len(), 1);
    uploads[0]
        .1
        .iter()
        .map(|f| (f.path.clone(), f.clone()))
        .collect()
}

fn text(f: &common::UploadedFile) -> String {
    String::from_utf8(f.content.clone()).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Environnement du conteneur cree, `CLE=valeur`.
fn created_env(b: &Bench) -> Vec<String> {
    let created = b.docker.created.lock().unwrap().clone();
    assert_eq!(created.len(), 1);
    created[0]
        .env()
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect()
}

/// Sorties simulees des mesures, valables pour chaque moteur.
fn measure_outputs(b: &Bench) {
    let mut out = b.docker.exec_output.lock().unwrap();
    out.insert("psql".into(), b"3\n".to_vec());
    out.insert("mysql".into(), b"3\n".to_vec());
    out.insert("mariadb".into(), b"3\n".to_vec());
    out.insert("mongosh".into(), b"4\n".to_vec());
    out.insert(
        "redis-cli".into(),
        b"# Clients\r\nconnected_clients:5\r\ncluster_connections:0\r\n".to_vec(),
    );
    out.insert("du".into(), b"4096\t/data\n".to_vec());
}

#[test]
fn exec_argv_never_use_a_shell() {
    for engine in Engine::ALL {
        let s = spec_for(engine);
        let plans = [ready(&s), connections(&s), size(engine), rotate(&s, &NEW)];
        for plan in plans {
            let plan = plan.unwrap_or_else(|| panic!("{engine:?} : plan manquant"));
            let argv = plan.argv;
            assert!(
                !["sh", "bash", "dash", "env"].contains(&argv[0]),
                "{engine:?} : shell {argv:?}"
            );
            for a in argv {
                // `-c` n'est permis qu'a psql (requete fixe), jamais a un shell.
                assert!(*a != "-c" || argv[0] == "psql", "{engine:?} : {argv:?}");
                // Jamais un mot de passe colle a l'option (`-p<mdp>`).
                assert!(
                    !(a.starts_with("-p") && a.len() > 2) && !a.starts_with("--password"),
                    "{engine:?} : {argv:?}"
                );
                assert!(
                    !a.starts_with("-a") || a.len() == 2,
                    "{engine:?} : {argv:?}"
                );
            }
            if matches!(engine, Engine::Mysql | Engine::Mariadb) && argv[0] != "du" {
                assert_eq!(
                    argv[1], "--defaults-extra-file=/run/ciphera/admin.cnf",
                    "{engine:?} : {argv:?}"
                );
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn no_password_in_any_exec_argv_or_env() {
    for engine in Engine::ALL {
        let b = bench();
        let s = spec_for(engine);
        b.ensure(&s).await;
        measure_outputs(&b);
        let (tx, rx) = mpsc::channel(64);
        b.dbs.measure(true, &tx).await;
        drop(tx);
        let msgs = drain(rx).await;
        assert!(!msgs.is_empty(), "{engine:?} : aucune mesure");
        // Environnement du conteneur (herite par chaque exec) et requete de
        // creation : aucun secret.
        let created = b.docker.created.lock().unwrap().clone();
        let body = serde_json::to_string(&create_body(&created[0])).unwrap();
        assert!(!leaks(body.as_bytes()), "{engine:?} : secret a la creation");
        assert!(!leaks(created_env(&b).join("\n").as_bytes()), "{engine:?}");
        let execs = b.docker.execs.lock().unwrap().clone();
        assert!(execs.len() >= 3, "{engine:?} : pret, connexions, taille");
        for call in &execs {
            assert!(
                !leaks(call.argv.join(" ").as_bytes()),
                "{engine:?} : secret dans un argv"
            );
            if engine == Engine::Redis && call.argv[0] == "redis-cli" {
                // Redis : le mot de passe administration sur stdin, seul.
                let mut expected = ADMIN.as_bytes().to_vec();
                expected.push(b'\n');
                assert!(call.stdin == expected, "{engine:?} : entree de redis-cli");
                assert!(call.argv.contains(&"--askpass".to_string()));
            } else if call.argv == POSTGRES_SQL_READ_ARGV {
                // Entretien du primaire : instructions fixes, sans secret.
                assert!(!leaks(&call.stdin), "{engine:?} : secret dans l'entretien");
            } else {
                assert!(call.stdin.is_empty(), "{engine:?} : entree non vide");
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn data_volumes_are_named_and_cover_the_image_volumes() {
    // `VOLUME` des images epinglees (relevees sur les images) : chacun est
    // couvert par le volume nomme de la base, jamais un volume anonyme.
    let expected: [(Engine, &[&str]); 5] = [
        (Engine::Postgresql, &["/var/lib/postgresql/data"]),
        (Engine::Mysql, &["/var/lib/mysql"]),
        (Engine::Mariadb, &["/var/lib/mysql"]),
        (Engine::Mongodb, &["/data/db", "/data/configdb"]),
        (Engine::Redis, &["/data"]),
    ];
    for (engine, targets) in expected {
        let b = bench();
        let s = spec_for(engine);
        b.ensure(&s).await;
        let created = b.docker.created.lock().unwrap().clone();
        let mounts = create_body(&created[0])
            .host_config
            .unwrap()
            .mounts
            .unwrap();
        let got: Vec<(&str, &str)> = mounts
            .iter()
            .map(|m| (m.source.as_deref().unwrap(), m.target.as_deref().unwrap()))
            .collect();
        let volume = database_volume(s.database_id, None);
        let want: Vec<(&str, &str)> = targets.iter().map(|t| (volume.as_str(), *t)).collect();
        assert_eq!(got, want, "{engine:?}");
        assert!(
            mounts
                .iter()
                .all(|m| m.typ == Some(bollard::models::MountTypeEnum::VOLUME))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn mongodb_config_volume_is_named() {
    let b = bench();
    let s = spec_for(Engine::Mongodb);
    b.ensure(&s).await;
    let created = b.docker.created.lock().unwrap().clone();
    let mounts = create_body(&created[0])
        .host_config
        .unwrap()
        .mounts
        .unwrap();
    let config = mounts
        .iter()
        .find(|m| m.target.as_deref() == Some("/data/configdb"))
        .expect("/data/configdb monte");
    assert_eq!(
        config.source.as_deref(),
        Some(database_volume(s.database_id, None).as_str())
    );
    assert_eq!(
        config.typ,
        Some(bollard::models::MountTypeEnum::VOLUME),
        "volume nomme, pas anonyme"
    );
}

#[tokio::test(start_paused = true)]
async fn redis_acl_file_uses_hashed_passwords() {
    let b = bench();
    let s = spec_for(Engine::Redis);
    b.ensure(&s).await;
    let files = uploaded(&b);
    assert_eq!(files.len(), 2);
    for f in files.values() {
        assert_eq!((f.uid, f.gid), (REDIS_UID, REDIS_GID));
        assert!(!leaks(&f.content), "mot de passe en clair chez Redis");
    }
    let sha =
        |p: &str| hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, p.as_bytes()).as_ref());
    assert_eq!(
        text(&files[REDIS_ACL_FILE]),
        format!(
            "user default off resetkeys resetchannels -@all\n\
             user ciphera_admin on #{} ~* &* +@all\n\
             user prod_main on #{} ~* &* +@all -@admin -@dangerous\n",
            sha(&ADMIN),
            sha(&APP)
        )
    );
    let conf = text(&files[REDIS_CONF_FILE]);
    assert!(conf.contains("\naclfile /run/ciphera/users.acl\n"));
    assert!(conf.contains("\nappendonly yes\n"));
    assert!(conf.contains("\ndir /data\n"));
    // Demarre sur ce fichier, sans aucune variable d'environnement.
    let created = b.docker.created.lock().unwrap().clone();
    let body = create_body(&created[0]);
    assert_eq!(
        body.cmd,
        Some(vec![
            "redis-server".to_string(),
            "/run/ciphera/redis.conf".to_string()
        ])
    );
    assert!(created_env(&b).is_empty());
}

#[tokio::test(start_paused = true)]
async fn mysql_root_is_local_only() {
    let b = bench();
    let s = spec_for(Engine::Mysql);
    b.ensure(&s).await;
    // L'entrypoint de MySQL laisse `MYSQL_ROOT_PASSWORD` et `MYSQL_PASSWORD`
    // dans l'environnement du moteur : aucun n'est fourni, ni en `_FILE`.
    assert_eq!(
        created_env(&b),
        [
            "MYSQL_ALLOW_EMPTY_PASSWORD=yes",
            "MYSQL_ROOT_HOST=localhost",
            "MYSQL_DATABASE=prod_main",
        ]
    );
    let files = uploaded(&b);
    let mut paths: Vec<&str> = files.keys().map(String::as_str).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            MYSQL_INIT_FILE,
            MYSQL_ADMIN_CNF,
            ADMIN_PASSWORD_FILE,
            APP_PASSWORD_FILE,
        ]
    );
    for f in files.values() {
        assert_eq!((f.uid, f.gid), (MYSQL_UID, MYSQL_GID));
    }
    assert!(files[ADMIN_PASSWORD_FILE].content == ADMIN.as_bytes());
    assert!(files[APP_PASSWORD_FILE].content == APP.as_bytes());
    assert!(
        text(&files[MYSQL_ADMIN_CNF]) == format!("[client]\nuser=root\npassword={}\n", *ADMIN),
        "fichier d'options du compte administration"
    );
    let init = text(&files[MYSQL_INIT_FILE]);
    assert!(
        !leaks(init.as_bytes()),
        "mot de passe en clair dans le script"
    );
    // root reste local : son mot de passe est pose sur root@localhost, et
    // aucun autre root n'est cree.
    assert!(init.contains("ALTER USER 'root'@'localhost' IDENTIFIED BY '%s';"));
    assert!(!init.contains("'root'@'%'"));
    assert!(init.contains("\"$(< /run/ciphera/admin_password)\""));
    assert!(init.contains("CREATE USER 'prod_main'@'%%' IDENTIFIED BY '%s';"));
    assert!(init.contains("\"$(< /run/ciphera/app_password)\""));
    assert!(init.contains("GRANT ALL ON \\`prod\\\\_main\\`.* TO 'prod_main'@'%';"));
    // Mot de passe de root pose avant toute autre operation : une
    // initialisation interrompue ne laisse jamais root sans mot de passe
    // avec le compte application deja cree.
    let alter = init.find("ALTER USER 'root'@'localhost'").unwrap();
    assert!(init.find("SQL_LOG_BIN=0").unwrap() < alter);
    assert!(alter < init.find("CREATE USER").unwrap());
    assert!(alter < init.find("GRANT ALL").unwrap());
    // Jamais exporte vers le moteur.
    assert!(init.starts_with("# ") && init.contains("\nexport -n MYSQL_ROOT_PASSWORD\n"));
    assert!(init.ends_with("MYSQL_ROOT_PASSWORD=\"$(< /run/ciphera/admin_password)\"\n"));

    // MariaDB : root local, comptes crees par des empreintes.
    let b = bench();
    let s = spec_for(Engine::Mariadb);
    b.ensure(&s).await;
    assert_eq!(
        created_env(&b),
        [
            "MARIADB_ROOT_PASSWORD_HASH_FILE=/run/ciphera/admin_hash",
            "MARIADB_ROOT_HOST=localhost",
            "MARIADB_DATABASE=prod_main",
            "MARIADB_USER=prod_main",
            "MARIADB_PASSWORD_HASH_FILE=/run/ciphera/app_hash",
            "MARIADB_AUTO_UPGRADE=1",
        ]
    );
    let files = uploaded(&b);
    assert!(
        text(&files[MYSQL_ADMIN_CNF]) == format!("[client]\nuser=root\npassword={}\n", *ADMIN),
        "fichier d'options du compte administration"
    );
}

#[tokio::test(start_paused = true)]
async fn mariadb_accounts_are_created_from_hashes() {
    let b = bench();
    let s = spec_for(Engine::Mariadb);
    b.ensure(&s).await;
    let files = uploaded(&b);
    let mut paths: Vec<&str> = files.keys().map(String::as_str).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            MYSQL_ADMIN_CNF,
            MARIADB_ADMIN_HASH_FILE,
            MARIADB_APP_HASH_FILE
        ]
    );
    for f in files.values() {
        assert_eq!((f.uid, f.gid), (MYSQL_UID, MYSQL_GID));
    }
    // `mysql_native_password` : `*` + SHA1(SHA1(mdp)) en hexadecimal
    // majuscule ; le mot de passe de l'application n'entre jamais dans le
    // conteneur.
    let native = |p: &str| {
        use aws_lc_rs::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
        let once = digest(&SHA1_FOR_LEGACY_USE_ONLY, p.as_bytes());
        format!(
            "*{}",
            hex(digest(&SHA1_FOR_LEGACY_USE_ONLY, once.as_ref()).as_ref()).to_uppercase()
        )
    };
    assert!(text(&files[MARIADB_ADMIN_HASH_FILE]) == native(&ADMIN));
    assert!(text(&files[MARIADB_APP_HASH_FILE]) == native(&APP));
    let app = APP.as_bytes();
    for f in files.values() {
        assert!(!f.content.windows(app.len()).any(|w| w == app));
    }
}

#[tokio::test(start_paused = true)]
async fn mongodb_init_script_reads_the_deposited_files() {
    let b = bench();
    let s = spec_for(Engine::Mongodb);
    b.ensure(&s).await;
    assert_eq!(
        created_env(&b),
        [
            "MONGO_INITDB_ROOT_USERNAME=ciphera_admin",
            "MONGO_INITDB_ROOT_PASSWORD_FILE=/run/ciphera/admin_password",
        ]
    );
    let files = uploaded(&b);
    let mut paths: Vec<&str> = files.keys().map(String::as_str).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            MONGODB_INIT_FILE,
            MONGOSH_CONF_FILE,
            ADMIN_PASSWORD_FILE,
            APP_PASSWORD_FILE
        ]
    );
    // `mongosh` sans telemetrie ni journaux (sinon ecrits dans `/data/db`).
    assert_eq!(MONGOSH_CONF_FILE, "etc/mongosh.conf");
    assert_eq!(text(&files[MONGOSH_CONF_FILE]), MONGOSH_CONF);
    assert_eq!(
        MONGOSH_CONF,
        "mongosh:\n  forceDisableTelemetry: true\n  disableLogging: true\n"
    );
    for f in files.values() {
        assert_eq!((f.uid, f.gid), (MONGODB_UID, MONGODB_GID));
    }
    let init = text(&files[MONGODB_INIT_FILE]);
    assert!(
        !leaks(init.as_bytes()),
        "mot de passe en clair dans le script"
    );
    assert!(init.contains(
        "db.getSiblingDB('prod_main').createUser({ user: 'prod_main', pwd: \
         fs.readFileSync('/run/ciphera/app_password', 'utf8'), roles: [{ role: \
         'readWrite', db: 'prod_main' }] });"
    ));
    // Compte administration limite a la boucle locale avant toute autre
    // operation (I1) : une initialisation interrompue ne le laisse jamais
    // joignable par le reseau.
    let restrict = "db.getSiblingDB('admin').updateUser('ciphera_admin', { \
         authenticationRestrictions: [{ clientSource: ['127.0.0.1'] }] });\n";
    assert!(init.contains(&format!(
        "const fs = require('fs');\n{restrict}db.getSiblingDB('prod_main')"
    )));
    assert!(init.find(restrict).unwrap() < init.find("createUser").unwrap());
}

#[test]
fn engine_accounts_and_capabilities() {
    let accounts = [
        (Engine::Postgresql, "postgres", POSTGRES_CAPS.as_slice()),
        (Engine::Mysql, "mysql", MYSQL_CAPS.as_slice()),
        (Engine::Mariadb, "mysql", MYSQL_CAPS.as_slice()),
        (Engine::Mongodb, "mongodb", MONGODB_CAPS.as_slice()),
        (Engine::Redis, "redis", REDIS_CAPS.as_slice()),
    ];
    for (engine, user, caps) in accounts {
        let s = spec_for(engine);
        for plan in [ready(&s), connections(&s), size(engine)] {
            assert_eq!(plan.unwrap().user, user, "{engine:?}");
        }
        let c = container_spec(&s, None);
        let body = create_body(&c);
        let host = body.host_config.unwrap();
        assert_eq!(host.cap_drop, Some(vec!["ALL".to_string()]));
        assert_eq!(
            host.cap_add,
            Some(caps.iter().map(|c| c.to_string()).collect()),
            "{engine:?}"
        );
        assert_eq!(
            host.security_opt,
            Some(vec!["no-new-privileges:true".to_string()])
        );
        assert!(host.port_bindings.is_none() && body.exposed_ports.is_none());
        assert_eq!(data_dir(engine), size(engine).unwrap().argv[2]);
    }
    // Capacites minimales, prouvees par `database_it` : aucun contournement
    // des droits en ecriture (DAC_OVERRIDE, FOWNER) hors PostgreSQL.
    assert_eq!(MYSQL_CAPS, ["CHOWN", "DAC_READ_SEARCH", "SETGID", "SETUID"]);
    assert_eq!(
        MONGODB_CAPS,
        ["CHOWN", "DAC_READ_SEARCH", "SETGID", "SETUID"]
    );
    assert_eq!(REDIS_CAPS, ["CHOWN", "SETGID", "SETPCAP", "SETUID"]);
    // Comptes des images epinglees : 999 partout (releve sur les images).
    assert_eq!((MYSQL_UID, MYSQL_GID), (999, 999));
    assert_eq!((MONGODB_UID, MONGODB_GID), (999, 999));
    assert_eq!((REDIS_UID, REDIS_GID), (999, 999));
}

#[tokio::test(start_paused = true)]
async fn measures_parse_each_engine() {
    // Connexion de la mesure deja retiree ; MongoDB l'exclut lui-meme.
    let expected = [
        (Engine::Postgresql, 2),
        (Engine::Mysql, 2),
        (Engine::Mariadb, 2),
        (Engine::Mongodb, 4),
        (Engine::Redis, 4),
    ];
    for (engine, connections) in expected {
        let b = bench();
        b.ensure(&spec_for(engine)).await;
        measure_outputs(&b);
        let (tx, rx) = mpsc::channel(64);
        b.dbs.measure(true, &tx).await;
        drop(tx);
        let msgs = drain(rx).await;
        let Some(AgentToControl::DatabaseStatus(status)) = msgs.last() else {
            panic!("{engine:?} : rapport attendu");
        };
        assert_eq!(status.connections, Some(connections), "{engine:?}");
        assert_eq!(status.used_bytes, Some(4096), "{engine:?}");
    }
    // Sortie inattendue : aucune valeur plutot qu'une fausse.
    assert_eq!(parse_connections(Engine::Redis, b"NOAUTH\n"), None);
    assert_eq!(parse_connections(Engine::Mysql, b"abc\n"), None);
    assert_eq!(parse_connections(Engine::Postgresql, b"0\n"), Some(0));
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
    // Autres ordres : pas de refus des bases.
    assert!(!answered_when_invalid(&ControlToAgent::RequestState));
    assert!(answered_when_invalid(&ControlToAgent::ServerOp {
        op_id,
        op: proto::ServerOp::Reboot,
    }));
    assert!(refusal(&ControlToAgent::RemoveDatabase { database_id }).is_none());
}

// --- gardes « prete » (I1, M3, M10) ------------------------------------------

/// `ready` de chaque moteur, fixe mot pour mot : ce sont les gardes qui
/// ecartent le serveur temporaire de l'initialisation (sans reseau pour
/// PostgreSQL, MySQL et MariaDB ; sans `--auth` pour MongoDB) et une
/// initialisation incomplete.
#[test]
fn ready_guards_reject_the_init_server_and_an_incomplete_init() {
    let argv = |engine| ready(&spec_for(engine)).unwrap().argv.to_vec();
    assert_eq!(
        argv(Engine::Postgresql),
        [
            "pg_isready",
            "-q",
            "-h",
            "127.0.0.1",
            "-p",
            "5432",
            "-U",
            "ciphera_admin",
            "-d",
            "ciphera_admin"
        ]
    );
    // MySQL : root authentifie (mot de passe pose : premiere operation du
    // script), serveur en reseau (le temporaire tourne en
    // `--skip-networking`), compte application cree (seul compte `%`) ;
    // sinon, une sous-requete a deux lignes fait echouer le client.
    assert_eq!(
        argv(Engine::Mysql),
        [
            "mysql",
            "--defaults-extra-file=/run/ciphera/admin.cnf",
            "--batch",
            "--skip-column-names",
            "--connect-timeout=5",
            "--execute=DO IF(@@skip_networking = 0 AND (SELECT COUNT(*) FROM mysql.user \
             WHERE host = '%') = 1, 0, (SELECT 1 UNION SELECT 2))"
        ]
    );
    // MariaDB evalue la sous-requete paresseusement : `SIGNAL`.
    assert_eq!(
        argv(Engine::Mariadb),
        [
            "mariadb",
            "--defaults-extra-file=/run/ciphera/admin.cnf",
            "--batch",
            "--skip-column-names",
            "--connect-timeout=5",
            "--delimiter=//",
            "--execute=BEGIN NOT ATOMIC IF NOT (@@skip_networking = 0 AND (SELECT COUNT(*) \
             FROM mysql.user WHERE host = '%') = 1) THEN SIGNAL SQLSTATE '45000'; END IF; END"
        ]
    );
    let mongo = argv(Engine::Mongodb);
    assert_eq!(
        mongo[..5],
        ["mongosh", "--quiet", "--nodb", "--norc", "--eval"]
    );
    assert_eq!(mongo.len(), 6);
    let script = mongo[5];
    // Serveur final (authentification appliquee), sinon on attend.
    assert!(script.contains(
        "if (!(o.parsed && o.parsed.security && o.parsed.security.authorization === \
         'enabled')) { quit(1); }"
    ));
    // Initialisation complete : restriction posee et compte application
    // cree ; sinon, code distinct, echec immediat.
    assert_eq!(MONGODB_INCOMPLETE_EXIT, 3);
    assert!(script.contains(
        "const u = a.getUser('ciphera_admin', { showAuthenticationRestrictions: true }); \
         if (!u || JSON.stringify(u.authenticationRestrictions) !== \
         '[{\"clientSource\":[\"127.0.0.1\"]}]' || \
         a.getCollection('system.users').countDocuments({}) !== 2) { quit(3); }"
    ));
    assert!(script.find("quit(1)").unwrap() < script.find("quit(3)").unwrap());
    assert_eq!(
        argv(Engine::Redis),
        [
            "redis-cli",
            "-e",
            "--no-auth-warning",
            "--user",
            "ciphera_admin",
            "--askpass",
            "PING"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn incomplete_mongodb_init_fails_at_once_with_a_fixed_message() {
    let b = bench();
    *b.docker.exec_exit.lock().unwrap() = MONGODB_INCOMPLETE_EXIT;
    let started = tokio::time::Instant::now();
    let msgs = b.ensure(&spec_for(Engine::Mongodb)).await;
    assert_eq!(
        states(&msgs).last(),
        Some(&failed(messages::INIT_INCOMPLETE))
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(messages::ALL.contains(&messages::INIT_INCOMPLETE));
    // Ce code ne veut rien dire chez les autres moteurs : on attend.
    let b = bench();
    *b.docker.exec_exit.lock().unwrap() = MONGODB_INCOMPLETE_EXIT;
    let msgs = b.ensure(&spec_for(Engine::Mysql)).await;
    assert_eq!(states(&msgs).last(), Some(&failed(messages::NOT_READY)));
}

#[tokio::test(start_paused = true)]
async fn mysql_runs_without_the_x_protocol() {
    let b = bench();
    b.ensure(&spec_for(Engine::Mysql)).await;
    let created = b.docker.created.lock().unwrap().clone();
    assert_eq!(
        create_body(&created[0]).cmd,
        Some(vec!["mysqld".to_string(), "--mysqlx=OFF".to_string()])
    );
}

#[test]
fn mongosh_conf_goes_into_the_image_etc() {
    // `/etc` de l'image n'est jamais recree (droits et proprietaire gardes).
    let files = vec![SecretFile {
        path: MONGOSH_CONF_FILE,
        uid: MONGODB_UID,
        gid: MONGODB_GID,
        content: zeroize::Zeroizing::new(MONGOSH_CONF.as_bytes().to_vec()),
    }];
    let archive = secret_archive(&files);
    let mut ar = tar::Archive::new(archive.as_slice());
    let paths: Vec<String> = ar
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(paths, [MONGOSH_CONF_FILE]);
}

// --- rotation et redemarrage (tache 7) ---------------------------------------

fn rotation(password: &str) -> DatabaseOpKind {
    DatabaseOpKind::RotatePassword {
        password: EnvValue::new(password.to_string()),
    }
}

/// Accuses d'operation : `(ok, message)`.
fn results(msgs: &[AgentToControl]) -> Vec<(bool, Option<String>)> {
    msgs.iter()
        .filter_map(|m| match m {
            AgentToControl::DatabaseOpResult { ok, message, .. } => Some((*ok, message.clone())),
            _ => None,
        })
        .collect()
}

fn refused(f: Failure) -> (bool, Option<String>) {
    (false, Some(message(f).to_string()))
}

const OK: (bool, Option<String>) = (true, None);

impl Bench {
    async fn op(
        &self,
        op_id: uuid::Uuid,
        id: DatabaseId,
        op: DatabaseOpKind,
    ) -> Vec<AgentToControl> {
        let (tx, rx) = mpsc::channel(64);
        self.dbs.op(op_id, id, op, &tx).await;
        drop(tx);
        drain(rx).await
    }

    /// Execs de l'instruction de rotation (argv de `rotate`).
    fn rotations(&self, engine: Engine) -> Vec<common::ExecCall> {
        let argv: Vec<String> = rotate(&spec_for(engine), &NEW)
            .unwrap()
            .argv
            .iter()
            .map(|a| a.to_string())
            .collect();
        self.docker
            .execs
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.argv == argv)
            .cloned()
            .collect()
    }

    fn count(&self, call: &str) -> usize {
        self.docker.calls().iter().filter(|c| *c == call).count()
    }

    fn last_upload(&self) -> HashMap<String, common::UploadedFile> {
        let uploads = self.docker.uploads.lock().unwrap().clone();
        uploads
            .last()
            .expect("un depot")
            .1
            .iter()
            .map(|f| (f.path.clone(), f.clone()))
            .collect()
    }
}

/// Operation enregistree : `None` absente, `Some(None)` tentee sans issue,
/// `Some(Some(ok))` issue definitive.
fn attempted(b: &Bench, op_id: uuid::Uuid) -> Option<Option<bool>> {
    b.state.database_op_done(op_id).unwrap().map(|d| d.ok)
}

fn sha256_hex(p: &str) -> String {
    hex(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, p.as_bytes()).as_ref())
}

#[tokio::test(start_paused = true)]
async fn postgres_rotation_sends_a_verifier_not_the_password() {
    use base64::Engine as _;
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    let msgs = b
        .op(uuid::Uuid::new_v4(), s.database_id, rotation(&NEW))
        .await;
    assert_eq!(results(&msgs), [OK]);
    let calls = b.rotations(Engine::Postgresql);
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.user, "postgres");
    assert_eq!(call.argv, POSTGRES_ROTATE_ARGV);
    assert!(
        !leaks(&call.stdin),
        "mot de passe en clair dans l'instruction"
    );
    let sql = String::from_utf8(call.stdin.clone()).unwrap();
    // Journalisation des instructions coupee avant l'instruction.
    assert!(sql.starts_with("SET log_statement = 'none';\nSET log_min_error_statement = 'panic';"));
    let verifier = sql
        .split("ALTER ROLE \"prod_main\" PASSWORD '")
        .nth(1)
        .and_then(|rest| rest.split('\'').next())
        .expect("instruction de rotation");
    // Verificateur du nouveau mot de passe, avec un sel neuf.
    let body = verifier.strip_prefix("SCRAM-SHA-256$4096:").unwrap();
    let salt_b64 = body.split('$').next().unwrap();
    let salt: [u8; scram::SALT_LEN] = base64::engine::general_purpose::STANDARD
        .decode(salt_b64)
        .unwrap()
        .try_into()
        .unwrap();
    assert_ne!(salt, [0u8; scram::SALT_LEN]);
    assert_eq!(
        scram::scram_sha256_verifier(&NEW, &salt, 4096).as_str(),
        verifier
    );
    // Secrets redeposes apres l'instruction, avec le nouveau verificateur.
    let order = b.docker.calls();
    let exec_at = order.iter().rposition(|c| c.ends_with(":psql")).unwrap();
    let upload_at = order
        .iter()
        .rposition(|c| c.starts_with("upload:"))
        .unwrap();
    assert!(exec_at < upload_at);
    let init = text(&b.last_upload()[POSTGRES_INIT_FILE]);
    assert!(!leaks(init.as_bytes()));
}

#[tokio::test(start_paused = true)]
async fn redis_rotation_uses_sha256_and_rewrites_the_acl_file_after() {
    let b = bench();
    let s = spec_for(Engine::Redis);
    b.ensure(&s).await;
    let msgs = b
        .op(uuid::Uuid::new_v4(), s.database_id, rotation(&NEW))
        .await;
    assert_eq!(results(&msgs), [OK]);
    let calls = b.rotations(Engine::Redis);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].argv, REDIS_ROTATE_ARGV);
    assert_eq!(calls[0].user, "redis");
    let input = String::from_utf8(calls[0].stdin.clone()).unwrap();
    // Authentification en `ciphera_admin` (memoire), puis l'empreinte seule.
    let lines: Vec<&str> = input.split("\r\n").collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0] == format!("AUTH ciphera_admin {}", *ADMIN), "AUTH");
    assert_eq!(
        lines[1],
        format!("ACL SETUSER prod_main resetpass #{}", sha256_hex(&NEW))
    );
    assert!(!input.contains(NEW.as_str()));
    assert!(!input.contains("ACL SAVE"));
    // Fichier ACL redepose apres l'instruction : nouvelle empreinte seule.
    let order = b.docker.calls();
    let exec_at = order
        .iter()
        .rposition(|c| c.ends_with(":redis-cli"))
        .unwrap();
    let upload_at = order
        .iter()
        .rposition(|c| c.starts_with("upload:"))
        .unwrap();
    assert!(exec_at < upload_at);
    let acl = text(&b.last_upload()[REDIS_ACL_FILE]);
    assert!(acl.contains(&format!("user prod_main on #{}", sha256_hex(&NEW))));
    assert!(!acl.contains(&sha256_hex(&APP)));
    assert!(!leaks(acl.as_bytes()));
}

#[tokio::test(start_paused = true)]
async fn rotation_password_never_in_argv_or_env() {
    for engine in Engine::ALL {
        let b = bench();
        let s = spec_for(engine);
        b.ensure(&s).await;
        let msgs = b
            .op(uuid::Uuid::new_v4(), s.database_id, rotation(&NEW))
            .await;
        assert_eq!(results(&msgs), [OK], "{engine:?}");
        let calls = b.rotations(engine);
        assert_eq!(calls.len(), 1, "{engine:?}");
        for call in b.docker.execs.lock().unwrap().iter() {
            assert!(
                !leaks(call.argv.join(" ").as_bytes()),
                "{engine:?} : secret dans un argv"
            );
            assert!(
                !["sh", "bash", "dash", "env"].contains(&call.argv[0].as_str()),
                "{engine:?} : shell"
            );
        }
        // Le clair n'est sur stdin que la ou le moteur l'exige (MySQL,
        // MongoDB) ; ailleurs, un verificateur ou une empreinte.
        let stdin = &calls[0].stdin;
        let plain = stdin.windows(NEW.len()).any(|w| w == NEW.as_bytes());
        assert_eq!(
            plain,
            matches!(engine, Engine::Mysql | Engine::Mongodb),
            "{engine:?} : clair sur stdin"
        );
        if engine == Engine::Mariadb {
            let sql = String::from_utf8(stdin.clone()).unwrap();
            assert!(sql.contains("ALTER USER 'prod_main'@'%' IDENTIFIED BY PASSWORD '*"));
        }
        if engine == Engine::Mysql {
            let sql = String::from_utf8(stdin.clone()).unwrap();
            assert!(sql.starts_with("SET SESSION sql_log_bin = 0;"));
            assert!(sql.contains("ALTER USER 'prod_main'@'%' IDENTIFIED BY '"));
        }
        // Environnement du conteneur : inchange, sans secret.
        assert!(!leaks(created_env(&b).join("\n").as_bytes()), "{engine:?}");
        // Fichiers redeposes : le nouveau mot de passe (en clair seulement
        // dans les fichiers que le moteur lit en clair, 0400).
        let files = b.last_upload();
        let with_new: Vec<&str> = files
            .values()
            .filter(|f| f.content.windows(NEW.len()).any(|w| w == NEW.as_bytes()))
            .map(|f| f.path.as_str())
            .collect();
        match engine {
            Engine::Mysql | Engine::Mongodb => assert_eq!(with_new, [APP_PASSWORD_FILE]),
            _ => assert!(with_new.is_empty(), "{engine:?} : {with_new:?}"),
        }
        if engine == Engine::Mariadb {
            let hash = &files[MARIADB_APP_HASH_FILE].content;
            assert!(!hash.windows(APP.len()).any(|w| w == APP.as_bytes()));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn rotation_replay_returns_the_recorded_result() {
    let b = bench();
    let s = spec_for(Engine::Redis);
    let id = s.database_id;
    b.ensure(&s).await;
    // `ok: false` enregistre : rendu tel quel, sans rien refaire.
    let refused_op = uuid::Uuid::new_v4();
    let bad = "x".repeat(8);
    assert_eq!(
        results(&b.op(refused_op, id, rotation(&bad)).await),
        [refused(Failure::Refused)]
    );
    let execs = b.docker.execs.lock().unwrap().len();
    assert_eq!(
        results(&b.op(refused_op, id, rotation(&NEW)).await),
        [refused(Failure::Refused)]
    );
    assert_eq!(b.docker.execs.lock().unwrap().len(), execs);
    // Rotation enregistree `ok` : rejouee, elle est reappliquee (revue Q09
    // I2) puis reaccusee.
    let op_id = uuid::Uuid::new_v4();
    assert_eq!(results(&b.op(op_id, id, rotation(&NEW)).await), [OK]);
    assert_eq!(results(&b.op(op_id, id, rotation(&NEW)).await), [OK]);
    assert_eq!(b.rotations(Engine::Redis).len(), 2);
    // Redemarrage enregistre : rendu sans redemarrer une seconde fois.
    let restart = uuid::Uuid::new_v4();
    assert_eq!(
        results(&b.op(restart, id, DatabaseOpKind::Restart).await),
        [OK]
    );
    assert_eq!(
        results(&b.op(restart, id, DatabaseOpKind::Restart).await),
        [OK]
    );
    assert_eq!(b.count(&format!("restart:{}", b.primary(id))), 1);
    assert_eq!(
        b.state.database_op_done(restart).unwrap().unwrap().ok,
        Some(true)
    );
}

/// Point de revue 2 et revue Q09 I2 : rotation appliquee, accuse perdu,
/// conteneur arrete ; puis le `State` suivant renvoie l'etat voulu (ancien
/// mot de passe) et l'operation. L'ordre d'arrivee est garde meme si la
/// tache de l'operation part la premiere : le moteur finit avec le nouveau
/// mot de passe, dans son fichier ACL comme en memoire.
#[tokio::test(start_paused = true)]
async fn replayed_rotation_after_a_stale_ensure_keeps_the_new_password() {
    let b = bench();
    let s = spec_for(Engine::Redis);
    let id = s.database_id;
    b.ensure(&s).await;
    let op_id = uuid::Uuid::new_v4();
    assert_eq!(results(&b.op(op_id, id, rotation(&NEW)).await), [OK]);
    b.docker.set_running(&b.primary(id), false);
    let (tx, rx) = mpsc::channel(64);
    let first = b.dbs.turn(id); // EnsureDatabase (ancien mot de passe)
    let second = b.dbs.turn(id); // DatabaseOp rejoue
    tokio::join!(
        b.dbs.op_in(second, op_id, id, rotation(&NEW), &tx),
        b.dbs.ensure_in(first, s.clone(), &tx),
    );
    drop(tx);
    let msgs = drain(rx).await;
    assert_eq!(results(&msgs), [OK]);
    let order = b.docker.calls();
    let started = order
        .iter()
        .rposition(|c| *c == format!("start:{}", b.primary(id)))
        .unwrap();
    let rotated = order
        .iter()
        .rposition(|c| c.ends_with(":redis-cli"))
        .unwrap();
    assert!(started < rotated, "rotation avant l'etat voulu");
    let acl = text(&b.last_upload()[REDIS_ACL_FILE]);
    assert!(acl.contains(&format!("user prod_main on #{}", sha256_hex(&NEW))));
}

#[tokio::test(start_paused = true)]
async fn rotation_with_unknown_outcome_is_not_recorded() {
    let b = bench();
    let s = spec(None);
    let id = s.database_id;
    b.ensure(&s).await;
    let restart = format!("restart:{}", b.primary(id));
    // Instruction sans issue dans son delai : pas d'accuse, tentative notee
    // (sans issue), et le conteneur est redemarre pour tuer l'exec.
    let op_id = uuid::Uuid::new_v4();
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Timeout]);
    assert!(b.op(op_id, id, rotation(&NEW)).await.is_empty());
    assert_eq!(attempted(&b, op_id), Some(None));
    assert_eq!(b.count(&restart), 1);
    // Code de sortie non nul (refus ou connexion perdue) : inconnu aussi,
    // sans redemarrage.
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Exit(2)]);
    assert!(b.op(op_id, id, rotation(&NEW)).await.is_empty());
    assert_eq!(attempted(&b, op_id), Some(None));
    assert_eq!(b.count(&restart), 1);
    // Exec coupe, redemarrage refuse : base marquee. L'essai suivant
    // recommence par le redemarrage et ne lance rien tant qu'il echoue.
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Fail]);
    b.docker
        .fail_restart
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(b.op(op_id, id, rotation(&NEW)).await.is_empty());
    let execs = b.docker.execs.lock().unwrap().len();
    assert!(b.op(op_id, id, rotation(&NEW)).await.is_empty());
    assert_eq!(
        b.docker.execs.lock().unwrap().len(),
        execs,
        "exec en parallele"
    );
    assert_eq!(b.count(&restart), 3);
    b.docker
        .fail_restart
        .store(false, std::sync::atomic::Ordering::SeqCst);
    // Trois redemarrages dans l'heure (M2) : plus aucun, rien ne part.
    assert!(b.op(op_id, id, rotation(&NEW)).await.is_empty());
    assert_eq!(b.count(&restart), 3);
    assert_eq!(b.docker.execs.lock().unwrap().len(), execs);
    // Une heure plus tard : redemarrage, puis rotation appliquee.
    tokio::time::advance(Duration::from_secs(3600)).await;
    assert_eq!(results(&b.op(op_id, id, rotation(&NEW)).await), [OK]);
    assert_eq!(b.count(&restart), 4);
    assert_eq!(attempted(&b, op_id), Some(Some(true)));
    assert_eq!(b.rotations(Engine::Postgresql).len(), 4);
}

#[tokio::test(start_paused = true)]
async fn rotation_not_applied_is_refused_and_recorded() {
    let b = bench();
    let s = spec(None);
    let id = s.database_id;
    // Base inconnue de ce serveur.
    let unknown = uuid::Uuid::new_v4();
    assert_eq!(
        results(&b.op(unknown, DatabaseId::new(), rotation(&NEW)).await),
        [refused(Failure::DatabaseMissing)]
    );
    assert_eq!(attempted(&b, unknown), Some(Some(false)));
    b.ensure(&s).await;
    // Garde « prete » en echec, puis sans issue : moteur indisponible avant
    // l'instruction.
    for (script, f) in [
        (Scripted::Exit(1), Failure::EngineUnavailable),
        (Scripted::Timeout, Failure::Timeout),
    ] {
        b.docker.exec_script.lock().unwrap().push_back(script);
        let op_id = uuid::Uuid::new_v4();
        assert_eq!(
            results(&b.op(op_id, id, rotation(&NEW)).await),
            [refused(f)]
        );
        assert_eq!(
            b.state
                .database_op_done(op_id)
                .unwrap()
                .unwrap()
                .message
                .as_deref(),
            Some(message(f))
        );
    }
    // Conteneur arrete.
    b.docker.set_running(&b.primary(id), false);
    assert_eq!(
        results(&b.op(uuid::Uuid::new_v4(), id, rotation(&NEW)).await),
        [refused(Failure::EngineUnavailable)]
    );
    assert!(b.rotations(Engine::Postgresql).is_empty());
    // Base retiree ensuite : absente.
    b.remove(id).await;
    assert_eq!(
        results(&b.op(uuid::Uuid::new_v4(), id, rotation(&NEW)).await),
        [refused(Failure::DatabaseMissing)]
    );
    for f in [
        Failure::Refused,
        Failure::EngineUnavailable,
        Failure::DatabaseMissing,
        Failure::Timeout,
        Failure::NoRandom,
    ] {
        assert!(messages::ALL.contains(&message(f)));
    }
}

/// Etat local illisible pour cet `op_id` : l'operation a pu partir avant
/// (issue inconnue) ; un echec de cet essai n'est pas accuse `ok: false`, elle
/// reste a renvoyer (revue Q07, N1). Un succes reste accuse.
#[tokio::test(start_paused = true)]
async fn unreadable_local_record_is_treated_as_attempted() {
    let b = bench();
    let op_id = uuid::Uuid::new_v4();
    // Ligne illisible (message en octets bruts, pas en texte).
    let raw = rusqlite::Connection::open(&b.path.0).unwrap();
    raw.execute(
        "INSERT INTO database_ops_done (op_id, ok, message, at) VALUES (?1, NULL, X'FF00', 0)",
        rusqlite::params![op_id.to_string()],
    )
    .unwrap();
    assert!(b.state.database_op_done(op_id).is_err());
    // Base inconnue : certainement pas appliquee d'ordinaire, mais l'histoire
    // de l'operation est inconnue : pas d'accuse.
    let msgs = b
        .op(op_id, DatabaseId::new(), DatabaseOpKind::Restart)
        .await;
    assert!(results(&msgs).is_empty(), "{msgs:?}");
    // Reussite : accusee.
    let s = spec(None);
    b.ensure(&s).await;
    let other = uuid::Uuid::new_v4();
    raw.execute(
        "INSERT INTO database_ops_done (op_id, ok, message, at) VALUES (?1, NULL, X'FF00', 0)",
        rusqlite::params![other.to_string()],
    )
    .unwrap();
    assert_eq!(
        results(&b.op(other, s.database_id, rotation(&NEW)).await),
        [OK]
    );
}

#[tokio::test(start_paused = true)]
async fn reupload_failure_after_apply_still_acks_ok() {
    let b = bench();
    let s = spec_for(Engine::Redis);
    b.ensure(&s).await;
    b.docker
        .fail_upload
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let uploads = b.count(&format!("upload:{}", b.primary(s.database_id)));
    let op_id = uuid::Uuid::new_v4();
    let msgs = b.op(op_id, s.database_id, rotation(&NEW)).await;
    assert_eq!(results(&msgs), [OK]);
    // Un depot puis trois nouveaux essais.
    assert_eq!(
        b.count(&format!("upload:{}", b.primary(s.database_id))) - uploads,
        4
    );
    assert_eq!(attempted(&b, op_id), Some(Some(true)));
}

#[tokio::test(start_paused = true)]
async fn invalid_password_is_refused_without_echo() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    let execs = b.docker.execs.lock().unwrap().len();
    // Forme refusee : trop court, ou caractere hors de `[A-Za-z0-9]`.
    let short: String = NEW.chars().take(12).collect();
    let dashed = format!("{}-{}", *NEW, &NEW[..1]);
    for bad in [short, dashed] {
        let msgs = b
            .op(uuid::Uuid::new_v4(), s.database_id, rotation(&bad))
            .await;
        assert_eq!(results(&msgs), [refused(Failure::Refused)]);
        let debug = format!("{msgs:?}");
        assert!(!debug.contains(bad.as_str()), "mot de passe repris");
    }
    assert_eq!(b.docker.execs.lock().unwrap().len(), execs);
}

#[tokio::test(start_paused = true)]
async fn op_waits_for_running_ensure() {
    let b = bench();
    let s = spec(None);
    let id = s.database_id;
    *b.docker.pull_delay.lock().unwrap() = Duration::from_secs(20);
    let (tx, rx) = mpsc::channel(64);
    let op_id = uuid::Uuid::new_v4();
    let first = b.dbs.turn(id);
    let second = b.dbs.turn(id);
    tokio::join!(
        b.dbs.op_in(second, op_id, id, rotation(&NEW), &tx),
        b.dbs.ensure_in(first, s.clone(), &tx),
    );
    drop(tx);
    let msgs = drain(rx).await;
    // L'operation a attendu la creation : base connue et prete.
    assert_eq!(results(&msgs), [OK]);
    let order = b.docker.calls();
    let started = order
        .iter()
        .position(|c| *c == format!("start:{}", b.primary(id)))
        .unwrap();
    let rotated = order.iter().rposition(|c| c.ends_with(":psql")).unwrap();
    assert!(started < rotated);
    // Rapport de la base avant l'accuse de l'operation.
    assert!(matches!(
        msgs.last(),
        Some(AgentToControl::DatabaseOpResult { .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn restart_restarts_primary_and_replicas() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1, 2];
    let id = s.database_id;
    // Replicas crees par l'agent (tache 8).
    b.ensure(&s).await;
    let msgs = b
        .op(uuid::Uuid::new_v4(), id, DatabaseOpKind::Restart)
        .await;
    assert_eq!(results(&msgs), [OK]);
    assert_eq!(states(&msgs), [DatabaseState::Running]);
    let restarts: Vec<String> = b
        .docker
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("restart:"))
        .collect();
    assert_eq!(
        restarts,
        [
            format!("restart:{}", b.primary(id)),
            format!("restart:id-{}", database_container(id, Some(1))),
            format!("restart:id-{}", database_container(id, Some(2))),
        ]
    );
    // Base inconnue : absente.
    assert_eq!(
        results(
            &b.op(
                uuid::Uuid::new_v4(),
                DatabaseId::new(),
                DatabaseOpKind::Restart
            )
            .await
        ),
        [refused(Failure::DatabaseMissing)]
    );
    // Redemarrage refuse : issue inconnue, pas d'accuse.
    b.docker
        .fail_restart
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let op_id = uuid::Uuid::new_v4();
    assert!(results(&b.op(op_id, id, DatabaseOpKind::Restart).await).is_empty());
    assert_eq!(attempted(&b, op_id), None);
}

/// Point de revue 4, cote agent : journaux de l'agent (niveau `trace`)
/// d'une creation, d'une rotation reussie et de rotations en echec, sans
/// aucun mot de passe, verificateur ni empreinte.
#[tokio::test(start_paused = true)]
async fn agent_logs_never_contain_a_password() {
    #[derive(Clone, Default)]
    struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    for engine in Engine::ALL {
        let b = bench();
        let s = spec_for(engine);
        let id = s.database_id;
        b.ensure(&s).await;
        b.op(uuid::Uuid::new_v4(), id, rotation(&NEW)).await;
        // Rotation en echec : instruction coupee, puis depot refuse.
        b.docker
            .exec_script
            .lock()
            .unwrap()
            .extend([Scripted::Exit(0), Scripted::Fail]);
        b.op(uuid::Uuid::new_v4(), id, rotation(&APP)).await;
        b.docker
            .fail_upload
            .store(true, std::sync::atomic::Ordering::SeqCst);
        b.op(uuid::Uuid::new_v4(), id, rotation(&APP)).await;
        b.op(uuid::Uuid::new_v4(), id, DatabaseOpKind::Restart)
            .await;
    }
    let logs = capture.0.lock().unwrap().clone();
    assert!(!logs.is_empty(), "rien de journalise");
    assert!(!leaks(&logs), "mot de passe dans les journaux");
    let text = String::from_utf8_lossy(&logs);
    assert!(!text.contains("SCRAM-SHA-256$"), "verificateur journalise");
    for p in [APP.as_str(), NEW.as_str(), ADMIN.as_str()] {
        assert!(!text.contains(&sha256_hex(p)), "empreinte journalisee");
    }
    assert!(!text.contains("IDENTIFIED BY"), "instruction journalisee");
}

// --- corrections de la revue Q07 ----------------------------------------------

/// Revue Q07 I1 (sonde 1) : apres une issue inconnue, un echec avant
/// l'instruction au rejeu du meme `op_id` reste une issue inconnue (le
/// premier essai a pu appliquer le mot de passe), garde « prete » en echec
/// comme conteneur arrete.
#[tokio::test(start_paused = true)]
async fn unknown_then_guard_failure_is_not_refused() {
    let b = bench();
    let s = spec(None);
    let id = s.database_id;
    b.ensure(&s).await;
    let op_id = uuid::Uuid::new_v4();
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Timeout]);
    assert!(b.op(op_id, id, rotation(&NEW)).await.is_empty());
    // Apres le redemarrage qui tue l'exec, l'agent a attendu la base prete.
    let calls = b.docker.calls();
    let restarted = calls
        .iter()
        .rposition(|c| *c == format!("restart:{}", b.primary(id)))
        .unwrap();
    assert!(
        calls[restarted..]
            .iter()
            .any(|c| c.ends_with(":pg_isready")),
        "pas d'attente apres le redemarrage"
    );
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .push_back(Scripted::Exit(1));
    let r = results(&b.op(op_id, id, rotation(&NEW)).await);
    assert!(r.is_empty(), "issue inconnue puis ok:false : {r:?}");
    b.docker.set_running(&b.primary(id), false);
    let r = results(&b.op(op_id, id, rotation(&NEW)).await);
    assert!(r.is_empty(), "conteneur arrete au rejeu : {r:?}");
    assert_eq!(attempted(&b, op_id), Some(None));
    // Une autre operation, jamais tentee : refus certain, accuse.
    assert_eq!(
        results(&b.op(uuid::Uuid::new_v4(), id, rotation(&NEW)).await),
        [refused(Failure::EngineUnavailable)]
    );
}

/// Revue Q07 I2 (sonde 2) : depot en echec apres la rotation ; le prochain
/// `EnsureDatabase` redepose les fichiers meme conteneur en marche, y
/// compris apres un redemarrage de l'agent (marque persistante).
#[tokio::test(start_paused = true)]
async fn failed_reupload_is_retried_by_next_ensure() {
    let b = bench();
    let s = spec_for(Engine::Redis);
    let id = s.database_id;
    b.ensure(&s).await;
    b.docker
        .fail_upload
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        results(&b.op(uuid::Uuid::new_v4(), id, rotation(&NEW)).await),
        [OK]
    );
    assert!(b.state.database_marks(id).unwrap().secrets_stale);
    b.docker
        .fail_upload
        .store(false, std::sync::atomic::Ordering::SeqCst);
    // Agent redemarre : nouvelle memoire, meme etat local.
    let dbs = Databases::new(b.docker.clone(), b.state.clone(), b.ops.clone());
    let before = b.docker.uploads.lock().unwrap().len();
    let mut adopted = s.clone();
    adopted.app_password = EnvValue::new(NEW.clone());
    let (tx, rx) = mpsc::channel(64);
    dbs.ensure(adopted.clone(), &tx).await;
    drop(tx);
    assert_eq!(states(&drain(rx).await), [DatabaseState::Running]);
    assert!(
        b.docker.uploads.lock().unwrap().len() > before,
        "fichier ACL jamais redepose"
    );
    let acl = text(&b.last_upload()[REDIS_ACL_FILE]);
    assert!(acl.contains(&format!("user prod_main on #{}", sha256_hex(&NEW))));
    assert!(!b.state.database_marks(id).unwrap().secrets_stale);
    // Marque levee : plus de depot pour un conteneur en marche.
    let after = b.docker.uploads.lock().unwrap().len();
    let (tx, rx) = mpsc::channel(64);
    dbs.ensure(adopted, &tx).await;
    drop(tx);
    drain(rx).await;
    assert_eq!(b.docker.uploads.lock().unwrap().len(), after);
}

/// Revue Q07 I3, cote agent : code 3 de `psql` (erreur du script) = refus
/// certain, `ok: false` ; le meme code chez MySQL reste ambigu.
#[tokio::test(start_paused = true)]
async fn psql_script_error_is_a_certain_refusal() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Exit(3)]);
    let op_id = uuid::Uuid::new_v4();
    assert_eq!(
        results(&b.op(op_id, s.database_id, rotation(&NEW)).await),
        [refused(Failure::EngineRefused)]
    );
    assert_eq!(attempted(&b, op_id), Some(Some(false)));
    let b = bench();
    let s = spec_for(Engine::Mysql);
    b.ensure(&s).await;
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Exit(3)]);
    assert!(
        b.op(uuid::Uuid::new_v4(), s.database_id, rotation(&NEW))
            .await
            .is_empty()
    );
}

/// `Restart` d'une base qui ne redevient pas prete : `ok: false` avec un
/// message fixe (M7).
#[tokio::test(start_paused = true)]
async fn restart_of_a_base_never_ready_is_refused() {
    let b = bench();
    let s = spec(None);
    b.ensure(&s).await;
    *b.docker.exec_exit.lock().unwrap() = 1;
    let msgs = b
        .op(uuid::Uuid::new_v4(), s.database_id, DatabaseOpKind::Restart)
        .await;
    assert_eq!(results(&msgs), [refused(Failure::NotReady)]);
    assert_eq!(states(&msgs), [failed(messages::NOT_READY)]);
}

/// Agent redemarre, `EnsureDatabase` pas encore recu, conteneur present :
/// « Base indisponible. », pas « absente » (M4). Marque `stale_exec`
/// persistante (M3) : le redemarrage qui tue l'exec passe en premier.
#[tokio::test(start_paused = true)]
async fn after_an_agent_restart_marks_survive_and_base_is_unavailable() {
    let b = bench();
    let s = spec(None);
    let id = s.database_id;
    b.ensure(&s).await;
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Fail]);
    b.docker
        .fail_restart
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        b.op(uuid::Uuid::new_v4(), id, rotation(&NEW))
            .await
            .is_empty()
    );
    assert!(b.state.database_marks(id).unwrap().stale_exec);
    b.docker
        .fail_restart
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let dbs = Databases::new(b.docker.clone(), b.state.clone(), b.ops.clone());
    let (tx, rx) = mpsc::channel(64);
    dbs.op(uuid::Uuid::new_v4(), id, rotation(&NEW), &tx).await;
    drop(tx);
    assert_eq!(
        results(&drain(rx).await),
        [refused(Failure::EngineUnavailable)]
    );
    // Etat voulu recu : l'exec orphelin est tue avant l'instruction.
    let restarts = b.count(&format!("restart:{}", b.primary(id)));
    let (tx, rx) = mpsc::channel(64);
    dbs.ensure(s.clone(), &tx).await;
    dbs.op(uuid::Uuid::new_v4(), id, rotation(&NEW), &tx).await;
    drop(tx);
    assert_eq!(results(&drain(rx).await), [OK]);
    assert_eq!(b.count(&format!("restart:{}", b.primary(id))), restarts + 1);
    assert!(!b.state.database_marks(id).unwrap().stale_exec);
}

// --- replicas en lecture (PostgreSQL, tache 8) --------------------------------

fn replica_id(id: DatabaseId, n: u8) -> String {
    format!("id-{}", database_container(id, Some(n)))
}

/// Replicas du dernier rapport, `(rang, etat)`.
fn replica_states(msgs: &[AgentToControl]) -> Vec<(u8, DatabaseState)> {
    msgs.iter()
        .rev()
        .find_map(|m| match m {
            AgentToControl::DatabaseStatus(s) => Some(
                s.replicas
                    .iter()
                    .map(|r| (r.index, r.state.clone()))
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

/// Instructions des slots envoyees au primaire (stdin de `psql`), dans
/// l'ordre.
fn slot_sql(b: &Bench, id: DatabaseId) -> Vec<String> {
    let primary = b.primary(id);
    b.docker
        .execs
        .lock()
        .unwrap()
        .iter()
        .filter(|c| {
            c.container == primary
                && c.argv == POSTGRES_SQL_READ_ARGV
                && String::from_utf8_lossy(&c.stdin).contains("pg_replication_slots")
        })
        .map(|c| String::from_utf8(c.stdin.clone()).unwrap())
        .collect()
}

/// Position du premier appel `call` (absent : panique).
fn pos(calls: &[String], call: &str) -> usize {
    calls
        .iter()
        .position(|c| c == call)
        .unwrap_or_else(|| panic!("appel absent : {call}"))
}

/// Fichiers deposes dans le conteneur `cid`, par chemin (dernier depot).
fn uploaded_to(b: &Bench, cid: &str) -> HashMap<String, common::UploadedFile> {
    let uploads = b.docker.uploads.lock().unwrap().clone();
    uploads
        .iter()
        .rev()
        .find(|(c, _)| c == cid)
        .map(|(_, files)| files.iter().map(|f| (f.path.clone(), f.clone())).collect())
        .unwrap_or_default()
}

#[tokio::test(start_paused = true)]
async fn replica_is_created_on_the_database_network_only() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs).last(), Some(&DatabaseState::Running));
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Running)]);

    let net = database_network(id);
    let created = b.docker.created.lock().unwrap().clone();
    assert_eq!(created.len(), 2);
    // Primaire : WAL des slots borne.
    let primary = created
        .iter()
        .find(|c| c.name() == database_container(id, None))
        .unwrap();
    assert_eq!(
        create_body(primary).cmd,
        Some(POSTGRES_PRIMARY_CMD.iter().map(|c| c.to_string()).collect())
    );
    let r = created
        .iter()
        .find(|c| c.name() == database_container(id, Some(1)))
        .unwrap();
    assert_eq!(r.network(), net);
    assert_eq!(r.image(), pg17());
    let body = create_body(r);
    assert_eq!(body.user.as_deref(), Some(REPLICA_USER));
    assert_eq!(
        body.cmd,
        Some(REPLICA_ENTRYPOINT.iter().map(|c| c.to_string()).collect())
    );
    let host = body.host_config.unwrap();
    assert_eq!(host.network_mode.as_deref(), Some(net.as_str()));
    assert_eq!(host.publish_all_ports, Some(false));
    assert!(host.port_bindings.is_none());
    assert!(body.exposed_ports.is_none());
    assert_eq!(host.cap_drop, Some(vec!["ALL".to_string()]));
    // Aucune capacite : ni entrypoint en root, ni `gosu`.
    assert!(host.cap_add.unwrap_or_default().is_empty());
    assert_eq!(
        host.security_opt,
        Some(vec!["no-new-privileges:true".to_string()])
    );
    assert!(host.privileged.is_none() || host.privileged == Some(false));
    let mounts = host.mounts.unwrap();
    assert_eq!(mounts.len(), 1);
    assert_eq!(
        mounts[0].source.as_deref(),
        Some(database_volume(id, Some(1)).as_str())
    );
    assert_eq!(
        mounts[0].target.as_deref(),
        Some("/var/lib/postgresql/data")
    );
    let endpoints = body.networking_config.unwrap().endpoints_config.unwrap();
    assert_eq!(endpoints.len(), 1);
    assert_eq!(
        endpoints[&net].aliases,
        Some(vec!["prod-main-r1.db.internal".to_string()])
    );
    let labels = body.labels.unwrap();
    assert_eq!(labels[ROLE_LABEL], "database");
    assert_eq!(labels[DATABASE_LABEL], id.to_string());
    assert_eq!(labels[PROJECT_LABEL], "");
    assert!(
        b.docker
            .volumes
            .lock()
            .unwrap()
            .get(&database_volume(id, Some(1)))
            .is_some_and(|l| l.get(DATABASE_LABEL) == Some(&id.to_string()))
    );
    // Rattaches a ce seul reseau : le primaire et son replica.
    let mut members = vec![b.primary(id), replica_id(id, 1)];
    members.sort();
    assert_eq!(b.docker.attached_to(&net), members);

    // Cree, slot pose sur le primaire, fichiers deposes, puis demarre.
    let calls = b.docker.calls();
    let rid = replica_id(id, 1);
    let create = pos(
        &calls,
        &format!("create:{}", database_container(id, Some(1))),
    );
    let slots = calls
        .iter()
        .position(|c| *c == format!("exec:{}:psql", b.primary(id)))
        .unwrap();
    let upload = pos(&calls, &format!("upload:{rid}"));
    let start = pos(&calls, &format!("start:{rid}"));
    assert!(create < slots && slots < upload && upload < start);
    let sql = slot_sql(&b, id);
    assert_eq!(sql.len(), 1);
    assert!(sql[0].contains("unnest(ARRAY['ciphera_r1']::text[])"));
    // Garde « pret » du replica : en attente, flux de WAL etabli.
    let execs = b.docker.execs.lock().unwrap().clone();
    let ready: Vec<_> = execs.iter().filter(|c| c.container == rid).collect();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].argv, REPLICA_READY);
    assert_eq!(ready[0].user, "postgres");
    assert!(
        ready[0]
            .argv
            .last()
            .unwrap()
            .contains("pg_is_in_recovery()")
    );
    assert!(ready[0].argv.last().unwrap().contains("'streaming'"));
}

#[test]
fn replica_script_and_environment_are_fixed() {
    // Copie initiale seulement sans donnees, dans un dossier temporaire
    // renomme a la fin, puis le moteur.
    let script = REPLICA_SCRIPT;
    let at = |needle: &str| {
        script
            .find(needle)
            .unwrap_or_else(|| panic!("absent du script : {needle}"))
    };
    let test = at("if [ ! -d \"$data/pgdata\" ]; then");
    let log = at(REPLICA_BOOTSTRAP_LOG);
    let clean = at("rm -rf \"$data/pgdata.tmp\"");
    let copy = at("pg_basebackup ");
    let rename = at("mv \"$data/pgdata.tmp\" \"$data/pgdata\"");
    let fi = at("\nfi\n");
    let exec = at("exec postgres -D \"$data/pgdata\"");
    assert!(test < log && log < clean && clean < copy && copy < rename && rename < fi && fi < exec);
    for flag in [
        "--host=\"$CIPHERA_PRIMARY_HOST\"",
        "--username=ciphera_replication",
        "--no-password",
        "--pgdata=\"$data/pgdata.tmp\"",
        "--write-recovery-conf",
        "--wal-method=stream",
        "--slot=\"$CIPHERA_REPLICA_SLOT\"",
    ] {
        assert!(script.contains(flag), "{flag}");
    }
    assert!(script.starts_with('#'));
    assert!(script.contains("\nset -eu\n"));
    assert_eq!(script.matches("pg_basebackup").count(), 1);

    let mut s = spec(None);
    s.replicas = vec![2];
    let r = replica_spec(&s, 2);
    let env: Vec<String> = r.env().iter().map(|(k, v)| format!("{k}={v}")).collect();
    assert_eq!(
        env,
        [
            format!("PGDATA={REPLICA_PGDATA}"),
            "PGPASSFILE=/run/ciphera/pgpass".to_string(),
            "CIPHERA_PRIMARY_HOST=prod-main.db.internal".to_string(),
            "CIPHERA_REPLICA_SLOT=ciphera_r2".to_string(),
        ]
    );
    assert_eq!(format!("/{REPLICA_PGPASS_FILE}"), "/run/ciphera/pgpass");
    assert_eq!(format!("/{REPLICA_SCRIPT_FILE}"), REPLICA_ENTRYPOINT[1]);
    assert_eq!(replica_slot(3), "ciphera_r3");
}

#[test]
fn primary_upkeep_aligns_slots_and_pg_hba() {
    let plan = primary_upkeep(&[1, 3]);
    assert_eq!(plan.user, "postgres");
    assert_eq!(plan.argv, POSTGRES_SQL_READ_ARGV);
    let sql = String::from_utf8(plan.stdin.to_vec()).unwrap();
    let keep = "ARRAY['ciphera_r1', 'ciphera_r3']::text[]";
    let drop = format!(
        "(slot_name::text LIKE 'ciphera\\_r%' AND NOT (slot_name::text = ANY ({keep}))) \
         OR (slot_name::text = ANY ({keep}) AND wal_status = 'lost')"
    );
    let at = |needle: &str| {
        sql.find(needle)
            .unwrap_or_else(|| panic!("absent de l'entretien : {needle}"))
    };
    // pg_hba reecrit seulement s'il differe, puis relu.
    let stale = at(&format!(
        "SELECT current_setting('hba_file') AS ciphera_hba_file, pg_read_file(current_setting('hba_file')) IS DISTINCT FROM $ciphera_hba${POSTGRES_HBA}$ciphera_hba$ AS ciphera_hba_stale \\gset\n\\if :ciphera_hba_stale\n"
    ));
    let copy = at("COPY (SELECT unnest(ARRAY[$ciphera_hba$local all all trust$ciphera_hba$, ");
    assert!(sql.contains("$ciphera_hba$host all ciphera_replication all reject$ciphera_hba$"));
    assert!(sql.contains("])) TO :'ciphera_hba_file';\nSELECT pg_reload_conf();\n\\endif\n"));
    // Slots : perdus cites, puis tout `ciphera_r%` hors des rangs (et les
    // perdus) libere et supprime, puis les manquants crees.
    let lost = at(&format!(
        "SELECT '{LOST_SLOT_PREFIX}' || slot_name FROM pg_replication_slots WHERE slot_name::text = ANY ({keep}) AND wal_status = 'lost';"
    ));
    let terminate = at(&format!(
        "SELECT pg_terminate_backend(active_pid, 5000) FROM pg_replication_slots WHERE ({drop}) AND active_pid IS NOT NULL;"
    ));
    let dropped = at(&format!(
        "SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE {drop};"
    ));
    let create = at(&format!(
        "SELECT pg_create_physical_replication_slot(n::name, true) FROM unnest({keep}) AS n WHERE n NOT IN (SELECT slot_name::text FROM pg_replication_slots);"
    ));
    assert!(
        stale < copy && copy < lost && lost < terminate && terminate < dropped && dropped < create
    );
    // Aucun rang : rien n'est garde ni cree.
    let none = String::from_utf8(primary_upkeep(&[]).stdin.to_vec()).unwrap();
    assert!(none.contains("NOT (slot_name::text = ANY (ARRAY[]::text[]))"));
    assert!(none.contains("unnest(ARRAY[]::text[])"));
    // Sortie : seuls les slots perdus des rangs valides.
    let out = format!(
        "t\n{LOST_SLOT_PREFIX}ciphera_r2\n\n(ciphera_r1,)\n{LOST_SLOT_PREFIX}ciphera_r9\n{LOST_SLOT_PREFIX}autre\n"
    );
    assert_eq!(lost_slots(out.as_bytes()), [2]);
    assert!(lost_slots(b"").is_empty());
}

#[tokio::test(start_paused = true)]
async fn replica_bootstraps_only_when_pgdata_is_empty() {
    // Cote agent : le replica n'est cree qu'une fois, et un redemarrage le
    // relance sur ses donnees (le script ne copie que sans donnees, voir
    // `replica_script_and_environment_are_fixed` et `database_it`).
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    let rid = replica_id(id, 1);
    b.ensure(&s).await;
    let creates = |b: &Bench| {
        b.docker
            .calls()
            .iter()
            .filter(|c| c.starts_with("create:") && c.ends_with("-r1"))
            .count()
    };
    assert_eq!(creates(&b), 1);
    // Meme etat voulu : rien n'est recree ni redemarre.
    let before = b.docker.calls().len();
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Running)]);
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    assert!(
        after
            .iter()
            .all(|c| !c.contains("-r1") || c.starts_with("exec:")),
        "{after:?}"
    );
    // Arrete hors de l'agent : fichiers redeposes, puis redemarre, sur le
    // meme conteneur (meme volume).
    ciphera_agent::docker::DockerOps::stop(
        b.docker.as_ref(),
        &ciphera_agent::docker::ContainerId(rid.clone()),
    )
    .await
    .unwrap();
    let before = b.docker.calls().len();
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Running)]);
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    let upload = pos(&after, &format!("upload:{rid}"));
    let start = pos(&after, &format!("start:{rid}"));
    assert!(upload < start);
    assert_eq!(creates(&b), 1);
    assert!(!after.iter().any(|c| c.starts_with("rmvolume:")));
}

#[tokio::test(start_paused = true)]
async fn replica_removed_from_spec_is_deleted_with_its_volume() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1, 2, 3];
    let id = s.database_id;
    let msgs = b.ensure(&s).await;
    assert_eq!(
        replica_states(&msgs),
        [
            (1, DatabaseState::Running),
            (2, DatabaseState::Running),
            (3, DatabaseState::Running)
        ]
    );

    // 3 -> 1 : replicas 2 et 3 arretes, slots liberes, puis supprimes avec
    // leur volume ; le replica 1 n'est pas touche.
    s.replicas = vec![1];
    let before = b.docker.calls().len();
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Running)]);
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    let slots = pos(&after, &format!("exec:{}:psql", b.primary(id)));
    for n in [2, 3] {
        let rid = replica_id(id, n);
        let stop = pos(&after, &format!("stop:{rid}"));
        let remove = pos(&after, &format!("remove-v:{rid}"));
        let volume = pos(
            &after,
            &format!("rmvolume:{}", database_volume(id, Some(n))),
        );
        assert!(stop < slots && slots < remove && remove < volume);
        assert!(b.docker.container(&rid).is_none());
    }
    assert!(
        after
            .iter()
            .all(|c| !c.ends_with("-r1") || c.starts_with("exec:"))
    );
    let sql = slot_sql(&b, id);
    let last = sql.last().unwrap();
    // Seul le slot du replica 1 est garde : 2 et 3 sont supprimes.
    assert!(last.contains("NOT (slot_name::text = ANY (ARRAY['ciphera_r1']::text[]))"));
    assert!(last.contains("unnest(ARRAY['ciphera_r1']::text[])"));

    // 1 -> 0, puis le meme ordre rejoue : rien de plus.
    s.replicas = vec![];
    let msgs = b.ensure(&s).await;
    assert!(replica_states(&msgs).is_empty());
    assert!(b.docker.container(&replica_id(id, 1)).is_none());
    assert!(
        !b.docker
            .volumes
            .lock()
            .unwrap()
            .keys()
            .any(|v| v.contains("-r"))
    );
    assert!(
        slot_sql(&b, id)
            .last()
            .unwrap()
            .contains("unnest(ARRAY[]::text[])")
    );
    let before = b.docker.calls().len();
    let sql_before = slot_sql(&b, id).len();
    b.ensure(&s).await;
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    assert!(
        after
            .iter()
            .all(|c| !c.contains("-r") && !c.starts_with("stop:")),
        "{after:?}"
    );
    // Entretien rejoue a l'identique : aucun slot garde.
    let sql = slot_sql(&b, id);
    assert_eq!(sql.len(), sql_before + 1);
    assert!(sql.last().unwrap().contains("unnest(ARRAY[]::text[])"));

    // 0 -> 2 : recrees.
    s.replicas = vec![1, 2];
    let msgs = b.ensure(&s).await;
    assert_eq!(
        replica_states(&msgs),
        [(1, DatabaseState::Running), (2, DatabaseState::Running)]
    );
    assert!(b.docker.container(&replica_id(id, 2)).is_some());
}

#[tokio::test(start_paused = true)]
async fn replica_removal_waits_for_its_slot() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    let rid = replica_id(id, 1);
    b.ensure(&s).await;
    // Slot non libere (primaire occupe) : le replica reste, arrete, et son
    // volume aussi ; le prochain ordre termine le retrait.
    s.replicas = vec![];
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Exit(3)]);
    b.ensure(&s).await;
    let c = b.docker.container(&rid).expect("replica garde");
    assert!(!c.running);
    assert!(
        b.docker
            .volumes
            .lock()
            .unwrap()
            .contains_key(&database_volume(id, Some(1)))
    );
    b.ensure(&s).await;
    assert!(b.docker.container(&rid).is_none());
    assert!(
        !b.docker
            .volumes
            .lock()
            .unwrap()
            .contains_key(&database_volume(id, Some(1)))
    );
}

#[tokio::test(start_paused = true)]
async fn new_replica_never_starts_without_its_slot() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    let rid = replica_id(id, 1);
    // Garde « prete » du primaire, puis slots refuses.
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Exit(1)]);
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs).last(), Some(&DatabaseState::Running));
    assert_eq!(replica_states(&msgs), [(1, failed(messages::START_FAILED))]);
    let calls = b.docker.calls();
    assert!(calls.contains(&format!("create:{}", database_container(id, Some(1)))));
    assert!(!calls.contains(&format!("upload:{rid}")));
    assert!(!calls.contains(&format!("start:{rid}")));
    // La mesure ne reecrit pas cet echec (revue Q08 M5), et ne teste pas
    // le replica.
    measure_outputs(&b);
    let execs_before = b.docker.execs.lock().unwrap().len();
    let (tx, rx) = mpsc::channel(64);
    b.dbs.measure(false, &tx).await;
    drop(tx);
    let measured = drain(rx).await;
    assert_eq!(
        replica_states(&measured),
        [(1, failed(messages::START_FAILED))]
    );
    assert!(
        b.docker.execs.lock().unwrap()[execs_before..]
            .iter()
            .all(|c| c.container != rid)
    );
    // Prochain ordre : slot pose, puis demarrage du meme conteneur.
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Running)]);
    let calls = b.docker.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.starts_with("create:") && c.ends_with("-r1"))
            .count(),
        1
    );
    assert!(calls.contains(&format!("start:{rid}")));
}

#[tokio::test(start_paused = true)]
async fn replica_not_synced_is_reported_then_measured() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    // Primaire pret, slot pose, puis replica jamais en flux.
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Exit(0)]);
    *b.docker.exec_exit.lock().unwrap() = 1;
    let msgs = b.ensure(&s).await;
    assert_eq!(states(&msgs).last(), Some(&DatabaseState::Running));
    // Jamais synchronise : copie initiale en cours (revue Q08 M1).
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Creating)]);
    // Copie finie entre-temps : la mesure suivante le voit pret.
    *b.docker.exec_exit.lock().unwrap() = 0;
    measure_outputs(&b);
    let (tx, rx) = mpsc::channel(64);
    b.dbs.measure(false, &tx).await;
    drop(tx);
    let msgs = drain(rx).await;
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Running)]);
    // Flux perdu : signale a la mesure suivante.
    *b.docker.exec_exit.lock().unwrap() = 1;
    let (tx, rx) = mpsc::channel(64);
    b.dbs.measure(false, &tx).await;
    drop(tx);
    let msgs = drain(rx).await;
    assert_eq!(
        replica_states(&msgs),
        [(1, failed(messages::REPLICA_NOT_SYNCED))]
    );
    assert!(b.docker.container(&replica_id(id, 1)).is_some());
}

#[tokio::test(start_paused = true)]
async fn replicas_refused_for_other_engines() {
    for engine in [
        Engine::Mysql,
        Engine::Mariadb,
        Engine::Mongodb,
        Engine::Redis,
    ] {
        let b = bench();
        let mut s = spec_for(engine);
        s.replicas = vec![1, 2];
        let id = s.database_id;
        let msgs = b.ensure(&s).await;
        assert_eq!(
            states(&msgs).last(),
            Some(&DatabaseState::Running),
            "{engine:?}"
        );
        assert_eq!(
            replica_states(&msgs),
            [
                (1, failed(messages::REPLICAS_POSTGRES_ONLY)),
                (2, failed(messages::REPLICAS_POSTGRES_ONLY))
            ],
            "{engine:?}"
        );
        let created = b.docker.created.lock().unwrap().clone();
        assert_eq!(created.len(), 1, "{engine:?}");
        assert_eq!(created[0].name(), database_container(id, None));
        assert!(
            b.docker.calls().iter().all(|c| !c.contains("-r")),
            "{engine:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn replica_password_not_in_argv_or_env() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1, 2];
    let id = s.database_id;
    b.ensure(&s).await;
    let created = b.docker.created.lock().unwrap().clone();
    assert_eq!(created.len(), 3);
    for c in &created {
        let body = serde_json::to_string(&create_body(c)).unwrap();
        assert!(
            !leaks(body.as_bytes()),
            "secret dans la requete de creation"
        );
        assert!(!leaks(format!("{c:?}").as_bytes()));
    }
    for call in b.docker.execs.lock().unwrap().iter() {
        assert!(
            !leaks(call.argv.join(" ").as_bytes()),
            "secret dans un argv"
        );
        assert!(!leaks(&call.stdin), "secret sur l'entree d'un exec");
        assert!(!["sh", "bash", "dash"].contains(&call.argv[0].as_str()));
    }
    for n in [1, 2] {
        let rid = replica_id(id, n);
        let labels = b.docker.container(&rid).unwrap().labels;
        assert!(!leaks(format!("{labels:?}").as_bytes()));
        // Deux fichiers, 0400 du compte `postgres` : le script (sans
        // secret) et le seul mot de passe de replication.
        let files = uploaded_to(&b, &rid);
        assert_eq!(files.len(), 2);
        let script = &files[REPLICA_SCRIPT_FILE];
        assert_eq!(script.content, REPLICA_SCRIPT.as_bytes());
        assert!(!leaks(&script.content));
        let pgpass = &files[REPLICA_PGPASS_FILE];
        let mut want = b"*:*:*:ciphera_replication:".to_vec();
        want.extend_from_slice(REPL.as_bytes());
        want.push(b'\n');
        assert!(pgpass.content == want, "fichier pgpass inattendu");
        for f in [script, pgpass] {
            assert_eq!((f.uid, f.gid), (POSTGRES_UID, POSTGRES_GID));
        }
        for other in [APP.as_str(), ADMIN.as_str()] {
            assert!(
                !pgpass
                    .content
                    .windows(other.len())
                    .any(|w| w == other.as_bytes()),
                "autre mot de passe dans le replica"
            );
        }
    }
    // Sans mot de passe de replication : aucun replica ne demarre.
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    s.replication_password = None;
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, failed(messages::START_FAILED))]);
    assert!(
        !b.docker
            .calls()
            .contains(&format!("start:{}", replica_id(s.database_id, 1)))
    );
}

#[tokio::test(start_paused = true)]
async fn rotation_and_restart_keep_the_replicas() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    b.ensure(&s).await;
    let before = b.docker.calls().len();
    let msgs = b
        .op(
            uuid::Uuid::new_v4(),
            id,
            DatabaseOpKind::RotatePassword {
                password: EnvValue::new(NEW.clone()),
            },
        )
        .await;
    assert_eq!(results(&msgs), [OK]);
    let msgs = b
        .op(uuid::Uuid::new_v4(), id, DatabaseOpKind::Restart)
        .await;
    assert_eq!(results(&msgs), [OK]);
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    // Le replica n'est que redemarre : ni recree, ni arrete, ni redepose.
    let touched: Vec<&String> = after.iter().filter(|c| c.contains("-r1")).collect();
    assert_eq!(touched, [&format!("restart:{}", replica_id(id, 1))]);
    // Etat voulu adopte (nouveau mot de passe) : replica garde tel quel.
    s.app_password = EnvValue::new(NEW.clone());
    let before = b.docker.calls().len();
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Running)]);
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    assert!(
        after
            .iter()
            .all(|c| !c.contains("-r1") || c.starts_with("exec:"))
    );
}

/// Donne une empreinte perimee au conteneur `cid` (spec changee).
fn outdate(b: &Bench, cid: &str) {
    b.docker
        .containers
        .lock()
        .unwrap()
        .get_mut(cid)
        .unwrap()
        .labels
        .insert(
            ciphera_agent::docker::SPEC_LABEL.to_string(),
            "perimee".into(),
        );
}

/// Conteneur non gere par l'agent au nom du replica `n` : sa creation
/// echoue (nom pris).
fn squat(b: &Bench, id: DatabaseId, n: u8) {
    b.docker.add_container(
        &format!("squat-{n}"),
        &database_container(id, Some(n)),
        &[],
        None,
    );
}

/// Aucune instruction d'entretien n'a garde (ni cree) le slot `slot`.
fn never_kept(b: &Bench, id: DatabaseId, slot: &str) -> bool {
    slot_sql(b, id).iter().all(|sql| {
        !sql.contains(&format!("unnest(ARRAY['{slot}'")) && !sql.contains(&format!(", '{slot}'"))
    })
}

#[tokio::test(start_paused = true)]
async fn failed_replica_creation_then_none_leaves_no_slot() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    squat(&b, id, 1);
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, failed(messages::START_FAILED))]);
    // Sans conteneur, aucun slot : l'entretien ne garde aucun rang.
    assert!(never_kept(&b, id, "ciphera_r1"));
    assert!(
        slot_sql(&b, id)
            .last()
            .unwrap()
            .contains("unnest(ARRAY[]::text[])")
    );
    // Puis `[]` : entretien toujours fait, tout `ciphera_r%` supprime.
    s.replicas = vec![];
    let before = slot_sql(&b, id).len();
    b.ensure(&s).await;
    let sql = slot_sql(&b, id);
    assert_eq!(sql.len(), before + 1);
    assert!(sql.last().unwrap().contains(
        "slot_name::text LIKE 'ciphera\\_r%' AND NOT (slot_name::text = ANY (ARRAY[]::text[]))"
    ));
    // Le conteneur d'un autre n'est jamais touche.
    assert!(b.docker.container("squat-1").is_some());
}

#[tokio::test(start_paused = true)]
async fn replica_recreation_failure_drops_its_slot() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    let rid = replica_id(id, 1);
    b.ensure(&s).await;
    // Spec changee et recreation impossible : l'ancien conteneur est arrete
    // proprement puis retire, et son slot n'est plus garde.
    outdate(&b, &rid);
    squat(&b, id, 1);
    let before = b.docker.calls().len();
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, failed(messages::START_FAILED))]);
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    assert!(pos(&after, &format!("stop:{rid}")) < pos(&after, &format!("remove:{rid}")));
    assert!(
        slot_sql(&b, id)
            .last()
            .unwrap()
            .contains("NOT (slot_name::text = ANY (ARRAY[]::text[]))")
    );
    // Nom libere : l'ordre suivant recree le replica sur un volume neuf
    // (son slot a ete recree, l'ancien volume attendrait du WAL recycle).
    b.docker.containers.lock().unwrap().remove("squat-1");
    let before = b.docker.calls().len();
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Running)]);
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    let volume = pos(
        &after,
        &format!("rmvolume:{}", database_volume(id, Some(1))),
    );
    let create = pos(
        &after,
        &format!("create:{}", database_container(id, Some(1))),
    );
    assert!(volume < create);
}

#[tokio::test(start_paused = true)]
async fn orphan_replica_volume_is_dropped_before_recreation() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    let rid = replica_id(id, 1);
    b.ensure(&s).await;
    // Volume du rang sans conteneur (suppression du volume en echec lors
    // d'un passage a `[]`, par exemple) : jamais reutilise.
    b.docker.containers.lock().unwrap().remove(&rid);
    let vol = database_volume(id, Some(1));
    assert!(b.docker.volumes.lock().unwrap().contains_key(&vol));
    let before = b.docker.calls().len();
    let msgs = b.ensure(&s).await;
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Running)]);
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    let volume = pos(&after, &format!("rmvolume:{vol}"));
    let create = pos(
        &after,
        &format!("create:{}", database_container(id, Some(1))),
    );
    assert!(volume < create, "{after:?}");
    assert!(b.docker.volumes.lock().unwrap().contains_key(&vol));
}

#[tokio::test(start_paused = true)]
async fn lost_slot_rebuilds_the_replica_on_a_fresh_volume() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1, 2];
    let id = s.database_id;
    b.ensure(&s).await;
    *b.docker.sql_output.lock().unwrap() = format!("{LOST_SLOT_PREFIX}ciphera_r2\n").into_bytes();
    let before = b.docker.calls().len();
    let msgs = b.ensure(&s).await;
    *b.docker.sql_output.lock().unwrap() = Vec::new();
    assert_eq!(
        replica_states(&msgs),
        [(1, DatabaseState::Running), (2, DatabaseState::Running)]
    );
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    let r2 = replica_id(id, 2);
    let upkeep = pos(&after, &format!("exec:{}:psql", b.primary(id)));
    let stop = pos(&after, &format!("stop:{r2}"));
    let remove = pos(&after, &format!("remove-v:{r2}"));
    let volume = pos(
        &after,
        &format!("rmvolume:{}", database_volume(id, Some(2))),
    );
    let create = pos(
        &after,
        &format!("create:{}", database_container(id, Some(2))),
    );
    let upload = pos(&after, &format!("upload:{r2}"));
    let start = pos(&after, &format!("start:{r2}"));
    assert!(upkeep < stop && stop < remove && remove < volume && volume < create);
    assert!(create < upload && upload < start);
    // Le replica 1 n'est pas touche.
    assert!(
        after
            .iter()
            .all(|c| !c.ends_with("-r1") || c.starts_with("exec:"))
    );
}

#[tokio::test(start_paused = true)]
async fn primary_is_reported_before_the_replicas_are_awaited() {
    let b = bench();
    let mut s = spec(None);
    s.replicas = vec![1];
    let id = s.database_id;
    // Primaire pret, entretien fait, puis replica jamais pret.
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Exit(0)]);
    *b.docker.exec_exit.lock().unwrap() = 1;
    let (tx, mut rx) = mpsc::channel(64);
    let dbs = b.dbs.clone();
    let spec1 = s.clone();
    let started = tokio::time::Instant::now();
    let task = tokio::spawn(async move { dbs.ensure(spec1, &tx).await });
    let mut seen = Vec::new();
    while let Some(m) = rx.recv().await {
        if let AgentToControl::DatabaseStatus(st) = m {
            seen.push((started.elapsed(), st.state));
        }
    }
    task.await.unwrap();
    let first_running = seen
        .iter()
        .find(|(_, st)| *st == DatabaseState::Running)
        .unwrap();
    assert!(first_running.0 < Duration::from_secs(1), "{seen:?}");
    let last = seen.last().unwrap();
    assert!(last.0 >= Duration::from_secs(180), "{seen:?}");

    // Replica deja en marche et pas pret : un seul essai, sans attente.
    let rid = replica_id(id, 1);
    let count = |b: &Bench| {
        b.docker
            .execs
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.container == rid)
            .count()
    };
    b.docker
        .exec_script
        .lock()
        .unwrap()
        .extend([Scripted::Exit(0), Scripted::Exit(0)]);
    let before = count(&b);
    let started = tokio::time::Instant::now();
    let msgs = b.ensure(&s).await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(count(&b), before + 1);
    assert_eq!(replica_states(&msgs), [(1, DatabaseState::Creating)]);
}

#[tokio::test(start_paused = true)]
async fn recreated_primary_is_stopped_before_removal() {
    let b = bench();
    let s = spec(None);
    let id = s.database_id;
    b.ensure(&s).await;
    outdate(&b, &b.primary(id));
    let before = b.docker.calls().len();
    b.ensure(&s).await;
    let after: Vec<String> = b.docker.calls()[before..].to_vec();
    let primary = b.primary(id);
    let stop = pos(&after, &format!("stop:{primary}"));
    let remove = pos(&after, &format!("remove:{primary}"));
    let create = pos(&after, &format!("create:{}", database_container(id, None)));
    assert!(stop < remove && remove < create);
}
