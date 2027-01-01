//! Bases managees contre un vrai Docker (PostgreSQL 17 du catalogue) :
//! ignores par defaut, executes par le job `agent-docker` de la CI
//! (`cargo test -p ciphera-agent -- --ignored --test-threads=1`).
#![cfg(unix)]

use std::process::{Command, Output};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ciphera_agent::database::Databases;
use ciphera_agent::docker::{
    BollardDocker, ContainerId, DockerOps, database_container, database_network,
};
use ciphera_agent::ops::Operations;
use ciphera_agent::state::StateDb;
use proto::{AgentToControl, DatabaseSpec, DatabaseState, EnvValue, ImageRef};
use shared::databases::{Engine, host, image_for};
use shared::ids::{DatabaseId, DeploymentId};
use tokio::sync::mpsc;

// Mots de passe d'essai assembles a l'execution (aucun litteral).
static APP: LazyLock<String> = LazyLock::new(|| ["Appli", "Reel", "Base"].concat().repeat(3));
static ADMIN: LazyLock<String> = LazyLock::new(|| ["Admin", "Reel", "Base"].concat().repeat(3));
static REPL: LazyLock<String> = LazyLock::new(|| ["Repli", "Reel", "Base"].concat().repeat(3));

fn leaks(hay: &[u8]) -> bool {
    [APP.as_str(), ADMIN.as_str(), REPL.as_str()]
        .iter()
        .any(|s| hay.windows(s.len()).any(|w| w == s.as_bytes()))
}

fn docker(args: &[&str]) -> Output {
    Command::new("docker").args(args).output().unwrap()
}

struct Bench {
    dir: std::path::PathBuf,
    docker: Arc<BollardDocker>,
    dbs: Arc<Databases<BollardDocker>>,
    spec: DatabaseSpec,
}

impl Bench {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("ciphera-db-it-{}", DeploymentId::new()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = StateDb::open(&dir.join("state.db")).unwrap();
        let docker = Arc::new(BollardDocker::connect().unwrap());
        let dbs = Arc::new(Databases::new(docker.clone(), state, Operations::default()));
        let spec = DatabaseSpec {
            database_id: DatabaseId::new(),
            engine: Engine::Postgresql,
            image: ImageRef(image_for(Engine::Postgresql, "17").unwrap().into()),
            name: "it-main".into(),
            link: None,
            replicas: Vec::new(),
            app_password: EnvValue::new(APP.clone()),
            admin_password: EnvValue::new(ADMIN.clone()),
            replication_password: Some(EnvValue::new(REPL.clone())),
        };
        Self {
            dir,
            docker,
            dbs,
            spec,
        }
    }

    fn container(&self) -> String {
        database_container(self.spec.database_id, None)
    }

    async fn ensure(&self) -> DatabaseState {
        let (tx, mut rx) = mpsc::channel(16);
        self.dbs.ensure(self.spec.clone(), &tx).await;
        drop(tx);
        let mut last = None;
        while let Some(m) = rx.recv().await {
            assert!(m.validate().is_ok());
            if let AgentToControl::DatabaseStatus(s) = m {
                last = Some(s.state);
            }
        }
        last.expect("rapport")
    }

    /// Environnement de PID 1 (le moteur), lu par l'exec bornee de l'agent.
    async fn pid1_environ(&self) -> Vec<u8> {
        self.docker
            .exec_read(
                &ContainerId(self.container()),
                "postgres",
                &["cat", "/proc/1/environ"],
                &[],
                Duration::from_secs(30),
                64 * 1024,
            )
            .await
            .expect("environnement de PID 1 lisible")
    }

    /// Mesures de l'agent (connexions et taille) : dernier rapport.
    async fn measure(&self) -> (Option<u32>, Option<u64>) {
        let (tx, mut rx) = mpsc::channel(16);
        self.dbs.measure(true, &tx).await;
        drop(tx);
        let mut last = None;
        while let Some(m) = rx.recv().await {
            assert!(m.validate().is_ok());
            if let AgentToControl::DatabaseStatus(s) = m {
                last = Some((s.connections, s.used_bytes));
            }
        }
        last.expect("rapport de mesure")
    }

    /// SQL en local dans le conteneur (socket, `trust`) : aucun mot de passe.
    fn psql(&self, sql: &str) -> Output {
        docker(&[
            "exec",
            "-u",
            "postgres",
            &self.container(),
            "psql",
            "-X",
            "-q",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "ciphera_admin",
            "-d",
            "ciphera_admin",
            "-c",
            sql,
        ])
    }

    async fn cleanup(&self) {
        let (tx, mut rx) = mpsc::channel(4);
        self.dbs.remove(self.spec.database_id, &tx).await;
        drop(tx);
        assert!(matches!(
            rx.recv().await,
            Some(AgentToControl::DatabaseRemoved { .. })
        ));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn postgres_17_is_ready_keeps_its_data_and_hides_its_secrets() {
    let b = Bench::new();
    let started = std::time::Instant::now();
    assert_eq!(b.ensure().await, DatabaseState::Running);
    assert!(started.elapsed() < std::time::Duration::from_secs(180));

    // Ni la configuration du conteneur ni ses processus ne montrent un
    // mot de passe (environnement et argv de PID 1).
    let inspect = docker(&["inspect", &b.container()]);
    assert!(inspect.status.success());
    assert!(!leaks(&inspect.stdout), "secret dans docker inspect");
    let procs = docker(&["exec", &b.container(), "cat", "/proc/1/cmdline"]);
    assert!(!leaks(&procs.stdout), "secret dans l'argv");
    // L'entrypoint retire `POSTGRES_*` avant d'executer le moteur.
    let environ = b.pid1_environ().await;
    assert!(!environ.is_empty());
    assert!(!leaks(&environ), "secret dans l'environnement de PID 1");

    // Mesures reelles : connexions (requete par `-c`) et `du -sb`.
    let (connections, used) = b.measure().await;
    assert!(connections.is_some(), "connexions non mesurees");
    assert!(used.is_some_and(|n| n > 0), "taille non mesuree");

    // Comptes crees par le script d'initialisation.
    let roles = b.psql("SELECT rolname FROM pg_roles WHERE rolname IN ('it_main', 'ciphera_replication') ORDER BY 1;");
    assert!(roles.status.success());
    let roles = String::from_utf8_lossy(&roles.stdout);
    assert!(roles.contains("it_main"));
    assert!(roles.contains("ciphera_replication"));

    // Donnees gardees a travers un redemarrage.
    assert!(
        b.psql("CREATE TABLE garde (x int); INSERT INTO garde VALUES (7);")
            .status
            .success()
    );
    assert!(docker(&["restart", &b.container()]).status.success());
    assert_eq!(b.ensure().await, DatabaseState::Running);
    let kept = b.psql("SELECT x FROM garde;");
    assert_eq!(String::from_utf8_lossy(&kept.stdout).trim(), "7");
    assert!(!leaks(&b.pid1_environ().await), "secret apres redemarrage");

    b.cleanup().await;
    assert!(!docker(&["inspect", &b.container()]).status.success());
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn postgres_has_no_egress_and_refuses_the_admin_account_over_tcp() {
    let b = Bench::new();
    assert_eq!(b.ensure().await, DatabaseState::Running);

    // Reseau interne : aucune sortie.
    let out = docker(&[
        "exec",
        &b.container(),
        "timeout",
        "5",
        "bash",
        "-c",
        "</dev/tcp/1.1.1.1/53",
    ]);
    assert!(!out.status.success(), "sortie reseau possible");

    // Depuis un autre conteneur du reseau : `ciphera_admin` refuse par
    // pg_hba.conf, quel que soit le mot de passe (aucun n'est donne).
    let net = database_network(b.spec.database_id);
    let target = format!(
        "host={} user=ciphera_admin dbname=ciphera_admin",
        host(&b.spec.name)
    );
    let out = docker(&[
        "run",
        "--rm",
        "--network",
        &net,
        &b.spec.image.0,
        "psql",
        "-w",
        &target,
        "-c",
        "SELECT 1",
    ]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("pg_hba.conf rejects connection"), "{err}");
    // Compte application sans mot de passe : SCRAM exige.
    let target = format!("host={} user=it_main dbname=it_main", host(&b.spec.name));
    let out = docker(&[
        "run",
        "--rm",
        "--network",
        &net,
        &b.spec.image.0,
        "psql",
        "-w",
        &target,
        "-c",
        "SELECT 1",
    ]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("password"), "{err}");

    b.cleanup().await;
}

/// Un exec qui lit stdin jusqu'a sa fin se termine : l'agent ferme bien
/// l'entree apres l'avoir ecrite (chemin des rotations, tache 7).
#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn exec_reading_stdin_terminates_once_stdin_is_written() {
    let b = Bench::new();
    assert_eq!(b.ensure().await, DatabaseState::Running);
    let input = "ligne lue sur stdin\n".repeat(4);
    let started = std::time::Instant::now();
    let out = b
        .docker
        .exec_read(
            &ContainerId(b.container()),
            "postgres",
            &["cat"],
            input.as_bytes(),
            Duration::from_secs(20),
            1024,
        )
        .await
        .expect("cat se termine");
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(out, input.as_bytes());
    // Meme chose avec le code de sortie seul (`exec_stdin`).
    let ran = b
        .docker
        .exec_stdin(
            &ContainerId(b.container()),
            "postgres",
            &["cat"],
            input.as_bytes(),
            Duration::from_secs(20),
        )
        .await
        .expect("cat se termine");
    assert_eq!(ran.exit_code, 0);
    b.cleanup().await;
}
