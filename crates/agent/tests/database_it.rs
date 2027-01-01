//! Bases managees contre un vrai Docker (PostgreSQL 17, MySQL 8.4,
//! MariaDB 11.4, MongoDB 8.0 et Redis 8 du catalogue) : ignores par defaut,
//! executes par le job `agent-docker` de la CI
//! (`cargo test -p ciphera-agent -- --ignored --test-threads=1`).
#![cfg(unix)]

use std::process::{Command, Output};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ciphera_agent::database::Databases;
use ciphera_agent::database::engines;
use ciphera_agent::docker::{
    BollardDocker, ContainerId, DockerOps, database_container, database_network,
};
use ciphera_agent::ops::Operations;
use ciphera_agent::state::StateDb;
use proto::{AgentToControl, DatabaseOpKind, DatabaseSpec, DatabaseState, EnvValue, ImageRef};
use shared::databases::{Engine, connection_url, host, image_for};
use shared::ids::{DatabaseId, DeploymentId};
use tokio::sync::mpsc;

// Mots de passe d'essai assembles a l'execution (aucun litteral).
static APP: LazyLock<String> = LazyLock::new(|| ["Appli", "Reel", "Base"].concat().repeat(3));
static ADMIN: LazyLock<String> = LazyLock::new(|| ["Admin", "Reel", "Base"].concat().repeat(3));
static REPL: LazyLock<String> = LazyLock::new(|| ["Repli", "Reel", "Base"].concat().repeat(3));
/// Mot de passe d'une rotation.
static NEW: LazyLock<String> = LazyLock::new(|| ["Neuf", "Reel", "Base"].concat().repeat(4));

fn leaks(hay: &[u8]) -> bool {
    [APP.as_str(), ADMIN.as_str(), REPL.as_str(), NEW.as_str()]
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
        Self::of(Engine::Postgresql)
    }

    /// Base de `engine`, derniere version du catalogue.
    fn of(engine: Engine) -> Self {
        let dir = std::env::temp_dir().join(format!("ciphera-db-it-{}", DeploymentId::new()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = StateDb::open(&dir.join("state.db")).unwrap();
        let docker = Arc::new(BollardDocker::connect().unwrap());
        let dbs = Arc::new(Databases::new(docker.clone(), state, Operations::default()));
        let image = match engine {
            Engine::Postgresql => image_for(engine, "17").unwrap(),
            _ => engine.versions()[0].image,
        };
        let spec = DatabaseSpec {
            database_id: DatabaseId::new(),
            engine,
            image: ImageRef(image.into()),
            name: "it-main".into(),
            link: None,
            replicas: Vec::new(),
            app_password: EnvValue::new(APP.clone()),
            admin_password: EnvValue::new(ADMIN.clone()),
            replication_password: (engine == Engine::Postgresql)
                .then(|| EnvValue::new(REPL.clone())),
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

    /// Compte du moteur (celui de PID 1 apres l'entrypoint).
    fn user(&self) -> &'static str {
        engines::ready(&self.spec).unwrap().user
    }

    /// Environnement de PID 1 (le moteur), lu par l'exec bornee de l'agent.
    async fn pid1_environ(&self) -> Vec<u8> {
        self.docker
            .exec_read(
                &ContainerId(self.container()),
                self.user(),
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

    /// Client de test sur le reseau de la base, image du moteur : `script`
    /// lit ses valeurs dans l'environnement (`env`, transmis par nom,
    /// jamais dans un argv).
    fn client(&self, env: &[(&str, &str)], script: &str) -> Output {
        let net = database_network(self.spec.database_id);
        let mut args = vec!["run", "--rm", "--network", net.as_str()];
        for (k, _) in env {
            args.extend(["-e", k]);
        }
        args.extend([self.spec.image.0.as_str(), "sh", "-c", script]);
        let mut cmd = Command::new("docker");
        for (k, v) in env {
            cmd.env(k, v);
        }
        cmd.args(&args).output().unwrap()
    }

    /// URL de connexion du compte application (`connection_url`), avec le
    /// mot de passe `password`.
    fn url_with(&self, password: &str) -> String {
        connection_url(
            self.spec.engine,
            &self.spec.name,
            password,
            &host(&self.spec.name),
        )
        .to_string()
    }

    /// `DatabaseOp` de l'agent ; son accuse `(ok, message)`, ou `None`.
    async fn op(&self, op: DatabaseOpKind) -> Option<(bool, Option<String>)> {
        let (tx, mut rx) = mpsc::channel(16);
        self.dbs
            .op(uuid::Uuid::new_v4(), self.spec.database_id, op, &tx)
            .await;
        drop(tx);
        let mut result = None;
        while let Some(m) = rx.recv().await {
            assert!(m.validate().is_ok());
            if let AgentToControl::DatabaseOpResult { ok, message, .. } = m {
                result = Some((ok, message));
            }
        }
        result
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

/// Sortie standard d'un client : une ligne egale a `want`.
fn has_line(out: &Output, want: &str) -> bool {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.trim() == want)
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Parties de l'URL MySQL/MariaDB `mysql://<user>:<mdp>@<hote>:<port>/<base>`
/// (mot de passe alphanumerique : aucun encodage).
fn mysql_parts(url: &str) -> (String, String, String, String) {
    let rest = url.strip_prefix("mysql://").expect("schema mysql");
    let (userinfo, rest) = rest.split_once('@').unwrap();
    let (user, password) = userinfo.split_once(':').unwrap();
    let (hostport, db) = rest.split_once('/').unwrap();
    let (host, port) = hostport.split_once(':').unwrap();
    assert_eq!(port, "3306");
    (user.into(), password.into(), host.into(), db.into())
}

/// Ecrit (`write`) puis relit une valeur par le compte application, depuis
/// un conteneur du reseau de la base, a partir de l'URL de connexion.
fn app_roundtrip(b: &Bench, write: bool) -> bool {
    app_roundtrip_with(b, write, &APP)
}

/// `app_roundtrip` avec le mot de passe `password`.
fn app_roundtrip_with(b: &Bench, write: bool, password: &str) -> bool {
    let url = b.url_with(password);
    let out = match b.spec.engine {
        Engine::Postgresql => {
            let sql = if write {
                "CREATE TABLE garde (x int); INSERT INTO garde VALUES (7); SELECT x FROM garde;"
            } else {
                "SELECT x FROM garde;"
            };
            b.client(
                &[("CIPHERA_IT_URL", &url), ("CIPHERA_IT_SQL", sql)],
                "psql -X -w -q -A -t \"$CIPHERA_IT_URL\" -c \"$CIPHERA_IT_SQL\"",
            )
        }
        Engine::Mysql => {
            let sql = if write {
                "CREATE TABLE garde (x int); INSERT INTO garde VALUES (7); SELECT x FROM garde;"
            } else {
                "SELECT x FROM garde;"
            };
            b.client(
                &[("CIPHERA_IT_URL", &url), ("CIPHERA_IT_SQL", sql)],
                "mysqlsh --sql --uri \"$CIPHERA_IT_URL\" --quiet-start=2 -e \"$CIPHERA_IT_SQL\"",
            )
        }
        Engine::Mariadb => {
            let (user, password, host, db) = mysql_parts(&url);
            let sql = if write {
                "CREATE TABLE garde (x int); INSERT INTO garde VALUES (7); SELECT x FROM garde;"
            } else {
                "SELECT x FROM garde;"
            };
            b.client(
                &[
                    ("MYSQL_PWD", &password),
                    ("CIPHERA_IT_USER", &user),
                    ("CIPHERA_IT_HOST", &host),
                    ("CIPHERA_IT_DB", &db),
                    ("CIPHERA_IT_SQL", sql),
                ],
                "mariadb -N -B -h \"$CIPHERA_IT_HOST\" -u \"$CIPHERA_IT_USER\" \
                 \"$CIPHERA_IT_DB\" -e \"$CIPHERA_IT_SQL\"",
            )
        }
        Engine::Mongodb => {
            let js = if write {
                "db.garde.insertOne({ x: 7 }); print(db.garde.findOne().x)"
            } else {
                "print(db.garde.findOne().x)"
            };
            b.client(
                &[("CIPHERA_IT_URL", &url), ("CIPHERA_IT_JS", js)],
                "mongosh --quiet \"$CIPHERA_IT_URL\" --eval \"$CIPHERA_IT_JS\"",
            )
        }
        Engine::Redis => {
            let cmd = if write {
                "redis-cli --no-auth-warning -u \"$CIPHERA_IT_URL\" SET garde 7 && \
                 redis-cli --no-auth-warning -u \"$CIPHERA_IT_URL\" GET garde"
            } else {
                "redis-cli --no-auth-warning -u \"$CIPHERA_IT_URL\" GET garde"
            };
            b.client(&[("CIPHERA_IT_URL", &url)], cmd)
        }
    };
    has_line(&out, "7")
}

/// Le compte administration (ou `default` pour Redis) est refuse depuis un
/// autre conteneur du reseau de la base, avec le bon mot de passe.
fn admin_refused_over_the_network(b: &Bench) {
    let h = host(&b.spec.name);
    match b.spec.engine {
        Engine::Mysql | Engine::Mariadb => {
            let client = if b.spec.engine == Engine::Mysql {
                "mysql"
            } else {
                "mariadb"
            };
            let out = b.client(
                &[
                    ("MYSQL_PWD", ADMIN.as_str()),
                    ("CIPHERA_IT_HOST", &h),
                    ("CIPHERA_IT_CLIENT", client),
                ],
                "\"$CIPHERA_IT_CLIENT\" -h \"$CIPHERA_IT_HOST\" -u root --connect-timeout=5 \
                 -e \"SELECT 1\"",
            );
            assert!(!out.status.success(), "root joignable par le reseau");
            assert!(stderr(&out).contains("Access denied"), "refus attendu");
        }
        Engine::Mongodb => {
            let url = format!("mongodb://ciphera_admin:{}@{h}:27017/admin", *ADMIN);
            let out = b.client(
                &[("CIPHERA_IT_URL", &url)],
                "mongosh --quiet \"$CIPHERA_IT_URL\" --eval \"db.runCommand({ ping: 1 }).ok\"",
            );
            assert!(
                !out.status.success(),
                "ciphera_admin joignable par le reseau"
            );
            let all = format!("{}{}", String::from_utf8_lossy(&out.stdout), stderr(&out));
            assert!(all.contains("Authentication failed"), "refus attendu");
        }
        // Redis ne restreint pas un compte par adresse (risque note, borne
        // par D9) : le compte `default`, lui, est desactive.
        Engine::Redis => {
            let out = b.client(
                &[("CIPHERA_IT_HOST", &h)],
                "redis-cli -h \"$CIPHERA_IT_HOST\" PING",
            );
            let all = format!("{}{}", String::from_utf8_lossy(&out.stdout), stderr(&out));
            assert!(all.contains("NOAUTH"), "compte default actif");
        }
        Engine::Postgresql => unreachable!("teste a part"),
    }
}

/// Un moteur du catalogue : pret en moins de 3 min, aucun secret dans la
/// configuration, les journaux, l'argv ou l'environnement du moteur,
/// mesures reelles, compte application joignable par son URL, compte
/// administration refuse par le reseau, donnees gardees au redemarrage.
async fn engine_is_usable_and_hides_its_secrets(engine: Engine) {
    let b = Bench::of(engine);
    let started = std::time::Instant::now();
    assert_eq!(b.ensure().await, DatabaseState::Running, "{engine:?}");
    assert!(started.elapsed() < Duration::from_secs(180));

    let inspect = docker(&["inspect", &b.container()]);
    assert!(inspect.status.success());
    assert!(!leaks(&inspect.stdout), "secret dans docker inspect");
    let cmdline = docker(&["exec", &b.container(), "cat", "/proc/1/cmdline"]);
    assert!(cmdline.status.success());
    assert!(!leaks(&cmdline.stdout), "secret dans l'argv du moteur");
    let environ = b.pid1_environ().await;
    assert!(!leaks(&environ), "secret dans l'environnement du moteur");

    let (connections, used) = b.measure().await;
    assert!(connections.is_some(), "connexions non mesurees");
    assert!(used.is_some_and(|n| n > 0), "taille non mesuree");

    assert!(app_roundtrip(&b, true), "compte application inutilisable");
    admin_refused_over_the_network(&b);

    assert!(docker(&["restart", &b.container()]).status.success());
    assert_eq!(b.ensure().await, DatabaseState::Running, "{engine:?}");
    assert!(app_roundtrip(&b, false), "donnees perdues au redemarrage");
    assert!(!leaks(&b.pid1_environ().await), "secret apres redemarrage");

    let logs = docker(&["logs", &b.container()]);
    assert!(
        !leaks(&logs.stdout) && !leaks(&logs.stderr),
        "secret dans les journaux du moteur"
    );
    if engine == Engine::Mongodb {
        // `mongosh` (execs de l'agent et de l'entrypoint) : ni journal dans
        // `/data/db`, ni telemetrie.
        let found = docker(&[
            "exec",
            &b.container(),
            "find",
            "/data/db/.mongodb",
            "-name",
            "*_log",
        ]);
        assert!(found.stdout.is_empty(), "journaux de mongosh dans /data/db");
        let telemetry = docker(&[
            "exec",
            "-u",
            "mongodb",
            &b.container(),
            "mongosh",
            "--quiet",
            "--nodb",
            "--norc",
            "--eval",
            "print(config.get('enableTelemetry'), config.get('disableLogging'))",
        ]);
        assert_eq!(
            String::from_utf8_lossy(&telemetry.stdout).trim(),
            "false true"
        );
    }

    b.cleanup().await;
    assert!(!docker(&["inspect", &b.container()]).status.success());
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn mysql_8_4_is_usable_and_hides_its_secrets() {
    engine_is_usable_and_hides_its_secrets(Engine::Mysql).await;
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn mariadb_11_4_is_usable_and_hides_its_secrets() {
    engine_is_usable_and_hides_its_secrets(Engine::Mariadb).await;
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn mongodb_8_0_is_usable_and_hides_its_secrets() {
    engine_is_usable_and_hides_its_secrets(Engine::Mongodb).await;
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn redis_8_is_usable_and_hides_its_secrets() {
    engine_is_usable_and_hides_its_secrets(Engine::Redis).await;
}

/// Rotation du compte application (tache 7) : l'ancien mot de passe est
/// refuse et le nouveau accepte, y compris apres un `docker restart` (les
/// fichiers deposes ont suivi : ACL de Redis, empreintes de MariaDB…) et un
/// redemarrage par l'agent ; ni les journaux du moteur ni sa configuration
/// ne citent le nouveau mot de passe ; une rotation rejouee reussit encore.
async fn rotation_holds_across_a_restart(engine: Engine) {
    let mut b = Bench::of(engine);
    assert_eq!(b.ensure().await, DatabaseState::Running, "{engine:?}");
    assert!(app_roundtrip_with(&b, true, &APP), "{engine:?} : avant");

    let rotate = || DatabaseOpKind::RotatePassword {
        password: EnvValue::new(NEW.clone()),
    };
    assert_eq!(b.op(rotate()).await, Some((true, None)), "{engine:?}");
    assert!(
        !app_roundtrip_with(&b, false, &APP),
        "{engine:?} : ancien mot de passe accepte"
    );
    assert!(
        app_roundtrip_with(&b, false, &NEW),
        "{engine:?} : nouveau mot de passe refuse"
    );
    // Instruction idempotente : rejouee, elle reussit encore.
    assert_eq!(b.op(rotate()).await, Some((true, None)), "{engine:?}");

    // Redemarrage hors de l'agent : le moteur relit ses fichiers.
    assert!(docker(&["restart", &b.container()]).status.success());
    // Etat voulu du plan de controle, qui a adopte le nouveau mot de passe.
    b.spec.app_password = EnvValue::new(NEW.clone());
    assert_eq!(b.ensure().await, DatabaseState::Running, "{engine:?}");
    assert!(
        !app_roundtrip_with(&b, false, &APP),
        "{engine:?} : ancien mot de passe accepte apres redemarrage"
    );
    assert!(
        app_roundtrip_with(&b, false, &NEW),
        "{engine:?} : nouveau mot de passe perdu au redemarrage"
    );

    // Redemarrage par l'agent (`Restart`).
    assert_eq!(
        b.op(DatabaseOpKind::Restart).await,
        Some((true, None)),
        "{engine:?}"
    );
    assert!(
        app_roundtrip_with(&b, false, &NEW),
        "{engine:?} : apres Restart"
    );

    let logs = docker(&["logs", &b.container()]);
    assert!(
        !leaks(&logs.stdout) && !leaks(&logs.stderr),
        "{engine:?} : secret dans les journaux du moteur"
    );
    let inspect = docker(&["inspect", &b.container()]);
    assert!(!leaks(&inspect.stdout), "{engine:?} : secret dans inspect");
    assert!(!leaks(&b.pid1_environ().await), "{engine:?} : environ");

    b.cleanup().await;
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn postgres_rotation_holds_across_a_restart() {
    rotation_holds_across_a_restart(Engine::Postgresql).await;
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn mysql_rotation_holds_across_a_restart() {
    rotation_holds_across_a_restart(Engine::Mysql).await;
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn mariadb_rotation_holds_across_a_restart() {
    rotation_holds_across_a_restart(Engine::Mariadb).await;
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn mongodb_rotation_holds_across_a_restart() {
    rotation_holds_across_a_restart(Engine::Mongodb).await;
}

#[tokio::test]
#[ignore = "vrai Docker : job agent-docker"]
async fn redis_rotation_holds_across_a_restart() {
    rotation_holds_across_a_restart(Engine::Redis).await;
}
