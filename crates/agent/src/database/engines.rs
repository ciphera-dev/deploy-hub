//! Tout ce qui depend du moteur : conteneur, fichiers secrets deposes,
//! commandes d'exec (argv fixes, jamais `sh -c`), dossier des donnees.
//!
//! Comptes : application (revele), administration (agent seulement).
//! Aucun mot de passe n'entre dans l'environnement du conteneur ni dans un
//! argv ; ils sont deposes en fichiers 0400 du compte du moteur, et les
//! comptes sont crees a partir d'empreintes quand le moteur le permet
//! (SCRAM pour PostgreSQL, `mysql_native_password` pour MariaDB,
//! `#sha256` pour Redis). Execs d'administration, par moteur :
//! - PostgreSQL : socket locale en tant que `postgres` (`trust` local) ;
//! - MySQL et MariaDB : fichier d'options depose, `--defaults-extra-file`
//!   en premier argument ;
//! - MongoDB : `mongosh --nodb`, script fixe qui lit le fichier depose ;
//! - Redis : `redis-cli --askpass`, mot de passe sur stdin (memoire).

use proto::DatabaseSpec;
use shared::databases::{Account, Engine, account_name, host, replica_host};
use zeroize::Zeroizing;

use super::scram;
use crate::docker::{
    APP_PIDS_LIMIT, AppLimits, ContainerSpec, DATABASE_LABEL, DATABASE_ROLE, MountSpec, ROLE_LABEL,
    SecretFile, database_container, database_network, database_volume, scope_labels,
};
use aws_lc_rs::digest::{SHA1_FOR_LEGACY_USE_ONLY, SHA256, digest};

/// Commande d'exec : compte, argv fixe, entree construite (effacee a sa
/// liberation ; `Debug` ne la montre pas).
pub struct ExecPlan {
    pub user: &'static str,
    pub argv: &'static [&'static str],
    pub stdin: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for ExecPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecPlan")
            .field("user", &self.user)
            .field("argv", &self.argv)
            .finish_non_exhaustive()
    }
}

/// Moteurs pris en charge par cet agent (tous ceux du catalogue ; un
/// nouveau moteur doit etre ajoute ici explicitement).
pub fn supported(engine: Engine) -> bool {
    match engine {
        Engine::Postgresql | Engine::Mysql | Engine::Mariadb | Engine::Mongodb | Engine::Redis => {
            true
        }
    }
}

/// Fichier du mot de passe du compte administration (PostgreSQL, MySQL,
/// MongoDB).
pub const ADMIN_PASSWORD_FILE: &str = "run/ciphera/admin_password";
/// Fichier du mot de passe du compte application, lu a l'initialisation
/// (MySQL, MongoDB).
pub const APP_PASSWORD_FILE: &str = "run/ciphera/app_password";

/// Compte, uid et gid du moteur dans son image officielle (Debian).
pub const POSTGRES_USER: &str = "postgres";
pub const POSTGRES_UID: u32 = 999;
pub const POSTGRES_GID: u32 = 999;
/// Capacites rendues apres `cap_drop: ALL` : celles de l'entrypoint de
/// l'image officielle (`chown`/`chmod` du dossier des donnees en root, puis
/// `gosu postgres`). Prouvees par `database_it`.
pub const POSTGRES_CAPS: [&str; 5] = ["CHOWN", "DAC_OVERRIDE", "FOWNER", "SETGID", "SETUID"];
/// Dossier des donnees de PostgreSQL (`PGDATA` de l'image, son `VOLUME`).
pub const POSTGRES_DATA_DIR: &str = "/var/lib/postgresql/data";
/// Fichier du mot de passe du compte administration (`POSTGRES_PASSWORD_FILE`).
pub const POSTGRES_ADMIN_FILE: &str = ADMIN_PASSWORD_FILE;
/// Script d'initialisation (lu par l'entrypoint au premier demarrage
/// seulement, source en tant que `postgres`).
pub const POSTGRES_INIT_FILE: &str = "docker-entrypoint-initdb.d/10-ciphera.sh";
/// Socket locale de PostgreSQL dans le conteneur.
pub const POSTGRES_SOCKET_DIR: &str = "/var/run/postgresql";
/// `pg_hba.conf` entier, dans l'ordre : socket locale sans mot de passe (les
/// execs de l'agent), compte administration jamais joignable par le reseau,
/// replication sur le reseau de la base seulement (`samenet` : le primaire
/// n'a que ce reseau, D9), compte replication refuse sur toute base (il ne
/// sert qu'au flux), tout le reste en SCRAM. Copie telle quelle sur les
/// replicas par `pg_basebackup`.
pub const POSTGRES_HBA: &str = "local all all trust\n\
host all ciphera_admin all reject\n\
host replication ciphera_replication samenet scram-sha-256\n\
host all ciphera_replication all reject\n\
host all all all scram-sha-256\n";
/// WAL garde au plus par un slot de replication (`max_slot_wal_keep_size`)
/// : un replica arrete ou en retard ne remplit jamais le volume du primaire
/// (au-dela, son slot est invalide et le replica est a recreer).
pub const POSTGRES_MAX_SLOT_WAL: &str = "max_slot_wal_keep_size=1GB";
/// Commande du primaire : le moteur de l'image, WAL des slots borne.
pub const POSTGRES_PRIMARY_CMD: [&str; 3] = ["postgres", "-c", POSTGRES_MAX_SLOT_WAL];

/// Compte `mysql` des images MySQL (Oracle Linux) et MariaDB (Ubuntu).
pub const MYSQL_USER: &str = "mysql";
pub const MYSQL_UID: u32 = 999;
pub const MYSQL_GID: u32 = 999;
/// Capacites de l'entrypoint de MySQL et de MariaDB, en root avant
/// `gosu mysql` :
/// - CHOWN : `chown` des dossiers du moteur ;
/// - DAC_READ_SEARCH : `find` dans des dossiers 0750/0700 de `mysql` (dont
///   `/var/lib/mysql-files`), et lecture des empreintes deposees (0400) par
///   MariaDB ; lecture seule, aucun contournement en ecriture ;
/// - SETGID, SETUID : `gosu mysql`.
pub const MYSQL_CAPS: [&str; 4] = ["CHOWN", "DAC_READ_SEARCH", "SETGID", "SETUID"];
/// Dossier des donnees de MySQL et de MariaDB (`VOLUME` des images).
pub const MYSQL_DATA_DIR: &str = "/var/lib/mysql";
/// Fichier d'options du compte administration (`root`, local seulement),
/// lu par les execs : `--defaults-extra-file` en premier argument.
pub const MYSQL_ADMIN_CNF: &str = "run/ciphera/admin.cnf";
/// Script d'initialisation de MySQL (source par l'entrypoint, en tant que
/// `mysql`, au premier demarrage seulement).
pub const MYSQL_INIT_FILE: &str = "docker-entrypoint-initdb.d/10-ciphera.sh";
/// Empreintes `mysql_native_password` des comptes de MariaDB
/// (`MARIADB_*_PASSWORD_HASH_FILE`).
pub const MARIADB_ADMIN_HASH_FILE: &str = "run/ciphera/admin_hash";
pub const MARIADB_APP_HASH_FILE: &str = "run/ciphera/app_hash";

/// Compte `mongodb` de l'image MongoDB.
pub const MONGODB_USER: &str = "mongodb";
pub const MONGODB_UID: u32 = 999;
pub const MONGODB_GID: u32 = 999;
/// Capacites de l'entrypoint de MongoDB, en root avant `gosu mongodb` :
/// - CHOWN : `find -exec chown` des dossiers des donnees ;
/// - DAC_READ_SEARCH : au redemarrage, ces dossiers contiennent des dossiers
///   0700 de `mongodb` ; sans elle, `find` echoue et le conteneur s'arrete ;
/// - SETGID, SETUID : `gosu mongodb` (les fichiers deposes sont lus apres,
///   par leur proprietaire).
pub const MONGODB_CAPS: [&str; 4] = ["CHOWN", "DAC_READ_SEARCH", "SETGID", "SETUID"];
/// Dossiers de MongoDB (`VOLUME` de l'image) : les donnees et celui d'un
/// serveur de configuration, tous deux sur le volume nomme.
pub const MONGODB_DATA_DIR: &str = "/data/db";
pub const MONGODB_CONFIG_DIR: &str = "/data/configdb";
/// Script d'initialisation de MongoDB (lu par `mongosh` au premier
/// demarrage seulement).
pub const MONGODB_INIT_FILE: &str = "docker-entrypoint-initdb.d/10-ciphera.js";
/// Configuration globale de `mongosh` (execs de l'agent et de
/// l'entrypoint) : telemetrie coupee (`DO_NOT_TRACK` n'est pas reconnu), et
/// aucun journal (sinon ecrit dans `$HOME`, c'est-a-dire `/data/db`, et
/// compte dans la taille mesuree). Sans secret.
pub const MONGOSH_CONF_FILE: &str = "etc/mongosh.conf";
pub const MONGOSH_CONF: &str = "mongosh:\n  forceDisableTelemetry: true\n  disableLogging: true\n";
/// Code de sortie de `ready` chez MongoDB : serveur final, mais
/// initialisation incomplete (restriction de `ciphera_admin` ou compte
/// application manquant) ; elle ne sera jamais rejouee, la base echoue.
pub const MONGODB_INCOMPLETE_EXIT: i64 = 3;

/// Compte `redis` de l'image Redis.
pub const REDIS_USER: &str = "redis";
pub const REDIS_UID: u32 = 999;
pub const REDIS_GID: u32 = 999;
/// Capacites de l'entrypoint de Redis, en root avant `setpriv --reuid
/// redis --bounding-set=-all` (apres quoi le moteur n'en a plus aucune) :
/// - CHOWN : `chown` du dossier des donnees ;
/// - SETPCAP : vider l'ensemble limitant (`--bounding-set=-all`) ;
/// - SETGID, SETUID : descente vers `redis` (sans elles, l'entrypoint
///   laisserait Redis tourner en root).
///
/// FOWNER ne servirait qu'au `chmod` d'un fichier de `redis` illisible par
/// lui (restauration a la main) : retiree.
pub const REDIS_CAPS: [&str; 4] = ["CHOWN", "SETGID", "SETPCAP", "SETUID"];
/// Dossier des donnees de Redis (`dir`).
pub const REDIS_DATA_DIR: &str = "/data";
/// Configuration fixe de Redis et sa liste d'acces (empreintes).
pub const REDIS_CONF_FILE: &str = "run/ciphera/redis.conf";
pub const REDIS_ACL_FILE: &str = "run/ciphera/users.acl";
/// Configuration de Redis : donnees persistees (AOF) dans `/data`, comptes
/// dans `users.acl`, mode protege inutile (compte `default` desactive).
pub const REDIS_CONF: &str = "# Ciphera : configuration fixe ; comptes dans users.acl (empreintes SHA-256).\n\
bind * -::*\n\
protected-mode no\n\
port 6379\n\
dir /data\n\
appendonly yes\n\
aclfile /run/ciphera/users.acl\n";

/// Conteneur de la base (`replica` : `None` pour le primaire) : image du
/// catalogue, seul reseau celui de la base (alias `<nom>.db.internal`),
/// aucun port publie, volume nomme sur le dossier des donnees,
/// `cap_drop: ALL` puis les capacites de l'entrypoint, `no-new-privileges`,
/// limites des applications. Environnement public seulement (noms de comptes
/// et chemins des fichiers deposes) : aucun mot de passe. Un replica part de
/// cette spec (nom et volume de son rang), completee par `replica_spec`.
pub fn container_spec(spec: &DatabaseSpec, replica: Option<u8>) -> ContainerSpec {
    let id = spec.database_id;
    let limits = AppLimits::node();
    let mut labels: Vec<(String, String)> = scope_labels(None, "", None)
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    for (k, v) in &mut labels {
        if k == ROLE_LABEL {
            *v = DATABASE_ROLE.to_string();
        }
    }
    labels.push((DATABASE_LABEL.to_string(), id.to_string()));
    let app = account_name(&spec.name, Account::App);
    let env = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    };
    let (env, caps, targets, cmd): (_, &[&str], &[&str], &[&str]) = match spec.engine {
        Engine::Postgresql => (
            vec![
                (
                    "POSTGRES_USER".to_string(),
                    account_name(&spec.name, Account::Admin),
                ),
                (
                    "POSTGRES_PASSWORD_FILE".to_string(),
                    format!("/{POSTGRES_ADMIN_FILE}"),
                ),
            ],
            &POSTGRES_CAPS,
            &[POSTGRES_DATA_DIR],
            &POSTGRES_PRIMARY_CMD,
        ),
        // L'entrypoint de MySQL laisse `MYSQL_ROOT_PASSWORD` et
        // `MYSQL_PASSWORD` dans l'environnement du moteur : aucun n'est
        // fourni. root (local seulement) n'a pas de mot de passe le temps de
        // l'initialisation (serveur temporaire sans reseau) ; le script
        // depose cree le compte application et pose celui de root.
        Engine::Mysql => (
            env(&[
                ("MYSQL_ALLOW_EMPTY_PASSWORD", "yes"),
                ("MYSQL_ROOT_HOST", "localhost"),
                ("MYSQL_DATABASE", app.as_str()),
            ]),
            &MYSQL_CAPS,
            &[MYSQL_DATA_DIR],
            // X Protocol (33060) coupe : un seul protocole sur le reseau.
            &["mysqld", "--mysqlx=OFF"],
        ),
        // MariaDB cree ses comptes a partir d'empreintes, et retire toutes
        // ses variables de mots de passe avant de lancer le moteur.
        Engine::Mariadb => (
            env(&[
                ("MARIADB_ROOT_PASSWORD_HASH_FILE", "/run/ciphera/admin_hash"),
                ("MARIADB_ROOT_HOST", "localhost"),
                ("MARIADB_DATABASE", app.as_str()),
                ("MARIADB_USER", app.as_str()),
                ("MARIADB_PASSWORD_HASH_FILE", "/run/ciphera/app_hash"),
                ("MARIADB_AUTO_UPGRADE", "1"),
            ]),
            &MYSQL_CAPS,
            &[MYSQL_DATA_DIR],
            &[],
        ),
        // L'entrypoint retire `MONGO_INITDB_*` avant de lancer le moteur.
        Engine::Mongodb => (
            env(&[
                ("MONGO_INITDB_ROOT_USERNAME", "ciphera_admin"),
                (
                    "MONGO_INITDB_ROOT_PASSWORD_FILE",
                    "/run/ciphera/admin_password",
                ),
            ]),
            &MONGODB_CAPS,
            // Meme volume nomme pour les deux `VOLUME` de l'image : jamais
            // de volume anonyme (un serveur seul n'ecrit pas configdb).
            &[MONGODB_DATA_DIR, MONGODB_CONFIG_DIR],
            &[],
        ),
        Engine::Redis => (
            Vec::new(),
            &REDIS_CAPS,
            &[REDIS_DATA_DIR],
            &["redis-server", "/run/ciphera/redis.conf"],
        ),
    };
    let volume = database_volume(id, replica);
    ContainerSpec {
        name: database_container(id, replica),
        image: spec.image.0.clone(),
        network: database_network(id),
        cmd: cmd.iter().map(|c| (*c).to_string()).collect(),
        env,
        env_is_public: true,
        user: None,
        mounts: targets
            .iter()
            .map(|t| MountSpec::Volume {
                name: volume.clone(),
                target: (*t).to_string(),
            })
            .collect(),
        cap_drop: vec!["ALL".to_string()],
        cap_add: caps.iter().map(|c| (*c).to_string()).collect(),
        no_new_privileges: true,
        security_opt: Vec::new(),
        unmask_system_paths: false,
        init: false,
        pids_limit: Some(APP_PIDS_LIMIT),
        memory: i64::try_from(limits.memory).ok(),
        nano_cpus: i64::try_from(limits.nano_cpus).ok(),
        labels,
        aliases: vec![host(&spec.name)],
        read_only_rootfs: false,
        extra_networks: Vec::new(),
    }
}

/// Script d'initialisation de PostgreSQL, au contenu fixe hormis les noms
/// (deja valides : `[a-z0-9_]`) et les verificateurs SCRAM : cree le compte
/// application et sa base, le compte replication, puis reecrit
/// `pg_hba.conf`. Jamais un mot de passe en clair.
pub fn postgres_init_script(
    app: &str,
    app_verifier: &str,
    replication_verifier: Option<&str>,
) -> Zeroizing<Vec<u8>> {
    let replication = account_name("", Account::Replication);
    // Capacite suffisante d'emblee : aucune reallocation ne laisse de copie.
    let mut s = Zeroizing::new(Vec::with_capacity(4096));
    let mut push = |parts: &[&str]| {
        for p in parts {
            s.extend_from_slice(p.as_bytes());
        }
    };
    push(&[
        "# Ciphera : comptes application et replication (verificateurs SCRAM),\n\
         # pg_hba.conf fixe. Lu une seule fois, a l'initialisation.\n\
         docker_process_sql <<'CIPHERA_SQL'\n",
    ]);
    push(&[
        "CREATE ROLE \"",
        app,
        "\" LOGIN PASSWORD '",
        app_verifier,
        "';\n",
    ]);
    push(&["CREATE DATABASE \"", app, "\" OWNER \"", app, "\";\n"]);
    push(&["REVOKE ALL ON DATABASE \"", app, "\" FROM PUBLIC;\n"]);
    push(&[
        "GRANT CONNECT, TEMPORARY ON DATABASE \"",
        app,
        "\" TO \"",
        app,
        "\";\n",
    ]);
    if let Some(v) = replication_verifier {
        push(&[
            "CREATE ROLE \"",
            replication.as_str(),
            "\" LOGIN REPLICATION PASSWORD '",
            v,
            "';\n",
        ]);
    }
    push(&["CIPHERA_SQL\ncat > \"$PGDATA/pg_hba.conf\" <<'CIPHERA_HBA'\n"]);
    push(&[POSTGRES_HBA, "CIPHERA_HBA\n"]);
    s
}

// --- Replicas en lecture (PostgreSQL) ----------------------------------------

/// Compte du moteur sur un replica, `uid:gid` : le script et le moteur
/// tournent directement sous `postgres`, sans entrypoint en root ni
/// capacite.
pub const REPLICA_USER: &str = "999:999";
/// Script fixe du replica (depose, lu par `bash` en tant que `postgres`).
pub const REPLICA_SCRIPT_FILE: &str = "run/ciphera/replica.sh";
/// Mot de passe du compte replication (`PGPASSFILE`, format `.pgpass`),
/// lu par `pg_basebackup` puis par le recepteur de WAL.
pub const REPLICA_PGPASS_FILE: &str = "run/ciphera/pgpass";
/// Commande fixe d'un replica : le script depose (`REPLICA_SCRIPT`).
pub const REPLICA_ENTRYPOINT: &[&str] = &["bash", "/run/ciphera/replica.sh"];
/// Donnees du replica : un sous-dossier du volume, cree d'un coup par
/// renommage (`REPLICA_SCRIPT`).
pub const REPLICA_PGDATA: &str = "/var/lib/postgresql/data/pgdata";
/// Ligne ecrite par le script avant la copie initiale (sans secret) : un
/// redemarrage ne la repete pas.
pub const REPLICA_BOOTSTRAP_LOG: &str = "ciphera: copie initiale du primaire";
/// Script du replica, contenu fixe (hote du primaire et slot lus dans
/// l'environnement public) :
/// 1. si les donnees n'existent pas encore, copie du primaire par
///    `pg_basebackup` en flux (slot du replica, `-R` : `standby.signal` et
///    `primary_conninfo` sans mot de passe, lu du fichier `PGPASSFILE`) dans
///    un dossier temporaire renomme a la fin : une copie interrompue est
///    refaite, jamais demarree ;
/// 2. puis `exec postgres` sur ces donnees (serveur en attente, lecture
///    seule).
pub const REPLICA_SCRIPT: &str = "# Ciphera : replica en lecture seule. Copie initiale du primaire, une\n\
# seule fois, puis le moteur. Aucun secret : mot de passe dans PGPASSFILE.\n\
set -eu\n\
umask 0077\n\
data=/var/lib/postgresql/data\n\
if [ ! -d \"$data/pgdata\" ]; then\n\
\techo \"ciphera: copie initiale du primaire\"\n\
\trm -rf \"$data/pgdata.tmp\"\n\
\tpg_basebackup --host=\"$CIPHERA_PRIMARY_HOST\" --port=5432 \\\n\
\t\t--username=ciphera_replication --no-password \\\n\
\t\t--pgdata=\"$data/pgdata.tmp\" --write-recovery-conf \\\n\
\t\t--wal-method=stream --slot=\"$CIPHERA_REPLICA_SLOT\" --checkpoint=fast\n\
\tmv \"$data/pgdata.tmp\" \"$data/pgdata\"\n\
fi\n\
exec postgres -D \"$data/pgdata\"\n";

/// Slot de replication physique du replica `index` sur le primaire.
pub fn replica_slot(index: u8) -> String {
    format!("ciphera_r{index}")
}

/// Conteneur du replica `index` (PostgreSQL seulement) : meme image que le
/// primaire, **seul reseau** celui de la base (alias `<nom>-r<n>.db.internal`),
/// aucun port publie, volume `database_volume(id, Some(n))`, compte
/// `postgres` des le depart (`REPLICA_USER`), `cap_drop: ALL` sans aucun
/// ajout, `no-new-privileges`. Commande fixe `REPLICA_ENTRYPOINT` ;
/// environnement public seulement (chemins, hote du primaire, slot).
pub fn replica_spec(spec: &DatabaseSpec, index: u8) -> ContainerSpec {
    let mut c = container_spec(spec, Some(index));
    let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
    c.env = vec![
        pair("PGDATA", REPLICA_PGDATA),
        pair("PGPASSFILE", "/run/ciphera/pgpass"),
        pair("CIPHERA_PRIMARY_HOST", &host(&spec.name)),
        pair("CIPHERA_REPLICA_SLOT", &replica_slot(index)),
    ];
    c.cmd = REPLICA_ENTRYPOINT
        .iter()
        .map(|a| (*a).to_string())
        .collect();
    c.user = Some(REPLICA_USER.to_string());
    c.cap_add = Vec::new();
    c.mounts = vec![MountSpec::Volume {
        name: database_volume(spec.database_id, Some(index)),
        target: POSTGRES_DATA_DIR.to_string(),
    }];
    c.aliases = vec![replica_host(&spec.name, index)];
    c
}

/// Fichiers deposes dans un replica avant chaque demarrage (0400,
/// `postgres`) : le script, et le mot de passe du compte replication en
/// format `.pgpass` (compte replication seulement, jamais les autres).
/// `None` sans mot de passe de replication.
pub fn replica_secret_files(spec: &DatabaseSpec) -> Option<Vec<SecretFile>> {
    let password = spec.replication_password.as_ref()?.expose();
    let mut pgpass = Zeroizing::new(Vec::with_capacity(32 + password.len()));
    pgpass.extend_from_slice(b"*:*:*:ciphera_replication:");
    pgpass.extend_from_slice(password.as_bytes());
    pgpass.push(b'\n');
    Some(vec![
        SecretFile {
            path: REPLICA_SCRIPT_FILE,
            uid: POSTGRES_UID,
            gid: POSTGRES_GID,
            content: Zeroizing::new(REPLICA_SCRIPT.as_bytes().to_vec()),
        },
        SecretFile {
            path: REPLICA_PGPASS_FILE,
            uid: POSTGRES_UID,
            gid: POSTGRES_GID,
            content: pgpass,
        },
    ])
}

/// Garde « pret » d'un replica, par la socket locale : serveur en attente
/// (`pg_is_in_recovery()`, donc en lecture seule) **et** flux de WAL
/// etabli depuis le primaire ; sinon une division par zero fait echouer
/// `psql` (code non nul).
pub const REPLICA_READY: &[&str] = &[
    "psql",
    "-X",
    "-q",
    "-A",
    "-t",
    "-v",
    "ON_ERROR_STOP=1",
    "-h",
    POSTGRES_SOCKET_DIR,
    "-U",
    "ciphera_admin",
    "-d",
    "ciphera_admin",
    "-c",
    "SELECT 1 / (pg_is_in_recovery() AND EXISTS (SELECT 1 FROM pg_stat_wal_receiver \
     WHERE status = 'streaming'))::int;",
];

pub fn replica_ready() -> ExecPlan {
    plan(POSTGRES_USER, REPLICA_READY)
}

/// `psql` d'administration qui lit ses instructions sur stdin et rend une
/// sortie brute (`-A -t`), pour l'entretien du primaire (`primary_upkeep`).
pub const POSTGRES_SQL_READ_ARGV: &[&str] = &[
    "psql",
    "-X",
    "-q",
    "-A",
    "-t",
    "-v",
    "ON_ERROR_STOP=1",
    "-h",
    POSTGRES_SOCKET_DIR,
    "-U",
    "ciphera_admin",
    "-d",
    "ciphera_admin",
];

/// Prefixe des lignes de sortie de `primary_upkeep` qui citent un slot
/// perdu (`wal_status = 'lost'`).
pub const LOST_SLOT_PREFIX: &str = "ciphera-lost:";

/// Entretien du primaire PostgreSQL a chaque `EnsureDatabase` (une seule
/// instruction, sur stdin, sans secret ; idempotente) :
/// - `pg_hba.conf` (chemin lu de `hba_file`) reecrit s'il differe de
///   `POSTGRES_HBA` (base creee avant une evolution de ce fichier), puis
///   `pg_reload_conf()` ; ecriture en place (`COPY` ne sait pas renommer) ;
/// - slots alignes sur `targets` (rangs dont le conteneur existe) : tout
///   slot `ciphera_r%` hors de `targets` est libere (emetteur de WAL
///   arrete) puis supprime, ce qui garantit qu'aucun slot ne reste sans son
///   replica ; un slot de `targets` perdu (`wal_status = 'lost'`) est cite
///   en sortie (`LOST_SLOT_PREFIX`), supprime et recree ; les slots
///   manquants de `targets` sont crees (WAL reserve aussitot).
pub fn primary_upkeep(targets: &[u8]) -> ExecPlan {
    let names: Vec<String> = targets
        .iter()
        .map(|&n| format!("'{}'", replica_slot(n)))
        .collect();
    let keep = format!("ARRAY[{}]::text[]", names.join(", "));
    let lines: Vec<String> = POSTGRES_HBA
        .lines()
        .map(|l| format!("$ciphera_hba${l}$ciphera_hba$"))
        .collect();
    let hba_lines = lines.join(", ");
    let drop = format!(
        "(slot_name::text LIKE 'ciphera\\_r%' AND NOT (slot_name::text = ANY ({keep}))) \
         OR (slot_name::text = ANY ({keep}) AND wal_status = 'lost')"
    );
    let sql = format!(
        "SET statement_timeout = '20s';\n\
         SELECT current_setting('hba_file') AS ciphera_hba_file, \
         pg_read_file(current_setting('hba_file')) IS DISTINCT FROM $ciphera_hba${POSTGRES_HBA}$ciphera_hba$ \
         AS ciphera_hba_stale \\gset\n\
         \\if :ciphera_hba_stale\n\
         COPY (SELECT unnest(ARRAY[{hba_lines}])) TO :'ciphera_hba_file';\n\
         SELECT pg_reload_conf();\n\
         \\endif\n\
         SELECT '{LOST_SLOT_PREFIX}' || slot_name FROM pg_replication_slots \
         WHERE slot_name::text = ANY ({keep}) AND wal_status = 'lost';\n\
         SELECT pg_terminate_backend(active_pid, 5000) FROM pg_replication_slots \
         WHERE ({drop}) AND active_pid IS NOT NULL;\n\
         SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE {drop};\n\
         SELECT pg_create_physical_replication_slot(n::name, true) FROM unnest({keep}) AS n \
         WHERE n NOT IN (SELECT slot_name::text FROM pg_replication_slots);\n"
    );
    ExecPlan {
        user: POSTGRES_USER,
        argv: POSTGRES_SQL_READ_ARGV,
        stdin: Zeroizing::new(sql.into_bytes()),
    }
}

/// Rangs des slots perdus cites par la sortie de `primary_upkeep`.
pub fn lost_slots(out: &[u8]) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(out) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| l.trim().strip_prefix(LOST_SLOT_PREFIX))
        .filter_map(|slot| slot.strip_prefix("ciphera_r")?.parse::<u8>().ok())
        .filter(|n| (1..=shared::databases::MAX_REPLICAS).contains(n))
        .collect()
}

/// Script d'initialisation de MySQL, source par l'entrypoint (bash, en
/// tant que `mysql`) au premier demarrage seulement : contenu fixe hormis le
/// nom du compte (deja valide : `[a-z0-9_]`). Les mots de passe sont lus des
/// fichiers deposes et passes au client `mysql` de l'entrypoint par un tube
/// (`printf`, commande interne) : ni le script, ni l'environnement du
/// moteur ne les contiennent. root reste `root@localhost`, et son mot de
/// passe est pose en premier (la session reste ouverte pour la suite) :
/// interrompue, l'initialisation n'est jamais rejouee, et `ready` refuse
/// une base sans compte application.
pub fn mysql_init_script(app: &str) -> Zeroizing<Vec<u8>> {
    // `_` est un joker dans le nom de base d'un GRANT : echappe (`\_`).
    let grant_db = app.replace('_', "\\\\_");
    let mut s = Zeroizing::new(Vec::with_capacity(1024));
    for part in [
        "# Ciphera : mot de passe de root@localhost et compte application, lus\n\
         # des fichiers deposes. Lu une seule fois, a l'initialisation.\n\
         export -n MYSQL_ROOT_PASSWORD\n\
         {\n\
         \tprintf '%s\\n' \"SET @@SESSION.SQL_LOG_BIN=0;\"\n\
         \tprintf \"ALTER USER 'root'@'localhost' IDENTIFIED BY '%s';\\n\" \
         \"$(< /run/ciphera/admin_password)\"\n\
         \tprintf \"CREATE USER '",
        app,
        "'@'%%' IDENTIFIED BY '%s';\\n\" \"$(< /run/ciphera/app_password)\"\n\
         \tprintf '%s\\n' \"GRANT ALL ON \\`",
        &grant_db,
        "\\`.* TO '",
        app,
        "'@'%';\"\n\
         } | docker_process_sql --database=mysql\n\
         # Pour l'arret du serveur temporaire, sans export vers le moteur.\n\
         MYSQL_ROOT_PASSWORD=\"$(< /run/ciphera/admin_password)\"\n",
    ] {
        s.extend_from_slice(part.as_bytes());
    }
    s
}

/// Script d'initialisation de MongoDB, lu par `mongosh` au premier
/// demarrage seulement : restreint d'abord `ciphera_admin` a la boucle
/// locale (interrompue, l'initialisation n'est jamais rejouee : le compte
/// administration ne reste jamais joignable par le reseau), puis cree le
/// compte application (`readWrite` sur sa base, mot de passe lu du fichier
/// depose). `ready` verifie les deux. Contenu fixe hormis le nom du compte.
pub fn mongodb_init_script(app: &str) -> Zeroizing<Vec<u8>> {
    let mut s = Zeroizing::new(Vec::with_capacity(1024));
    for part in [
        "// Ciphera : compte administration limite a la boucle locale, puis\n\
         // compte application. Lu une seule fois, a l'initialisation.\n\
         const fs = require('fs');\n\
         db.getSiblingDB('admin').updateUser('ciphera_admin', { \
         authenticationRestrictions: [{ clientSource: ['127.0.0.1'] }] });\n\
         db.getSiblingDB('",
        app,
        "').createUser({ user: '",
        app,
        "', pwd: fs.readFileSync('/run/ciphera/app_password', 'utf8'), roles: [{ role: \
         'readWrite', db: '",
        app,
        "' }] });\n",
    ] {
        s.extend_from_slice(part.as_bytes());
    }
    s
}

/// Hexadecimal de `bytes` (majuscules si `upper`).
fn push_hex(out: &mut Zeroizing<Vec<u8>>, bytes: &[u8], upper: bool) {
    let digits: &[u8; 16] = if upper {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    for b in bytes {
        out.push(digits[usize::from(b >> 4)]);
        out.push(digits[usize::from(b & 0x0f)]);
    }
}

/// Empreinte `mysql_native_password` de MariaDB : `*` puis
/// SHA1(SHA1(mot de passe)) en hexadecimal majuscule (format impose par le
/// moteur ; le mot de passe genere a 190 bits d'entropie).
pub fn mariadb_native_hash(password: &str) -> Zeroizing<Vec<u8>> {
    let once = digest(&SHA1_FOR_LEGACY_USE_ONLY, password.as_bytes());
    let twice = digest(&SHA1_FOR_LEGACY_USE_ONLY, once.as_ref());
    let mut out = Zeroizing::new(Vec::with_capacity(41));
    out.push(b'*');
    push_hex(&mut out, twice.as_ref(), true);
    out
}

/// Liste d'acces de Redis : `default` desactive, administration, et
/// application sans `@admin` ni `@dangerous` ; mots de passe en `#<sha256>`
/// (format impose par Redis), jamais en clair.
pub fn redis_acl(app: &str, app_password: &str, admin_password: &str) -> Zeroizing<Vec<u8>> {
    let mut s = Zeroizing::new(Vec::with_capacity(512));
    s.extend_from_slice(b"user default off resetkeys resetchannels -@all\nuser ciphera_admin on #");
    push_hex(
        &mut s,
        digest(&SHA256, admin_password.as_bytes()).as_ref(),
        false,
    );
    s.extend_from_slice(b" ~* &* +@all\nuser ");
    s.extend_from_slice(app.as_bytes());
    s.extend_from_slice(b" on #");
    push_hex(
        &mut s,
        digest(&SHA256, app_password.as_bytes()).as_ref(),
        false,
    );
    s.extend_from_slice(b" ~* &* +@all -@admin -@dangerous\n");
    s
}

/// Fichier d'options du client MySQL ou MariaDB pour `root` (execs de
/// l'agent) : lu par `--defaults-extra-file`, jamais passe en argument.
fn mysql_admin_cnf(admin_password: &str) -> Zeroizing<Vec<u8>> {
    let mut s = Zeroizing::new(Vec::with_capacity(64 + admin_password.len()));
    s.extend_from_slice(b"[client]\nuser=root\npassword=");
    s.extend_from_slice(admin_password.as_bytes());
    s.push(b'\n');
    s
}

/// Fichiers secrets a deposer avant chaque demarrage d'un conteneur neuf
/// (0400, compte du moteur) ; `None` si l'aleatoire du systeme manque (sel
/// des verificateurs).
pub fn secret_files(spec: &DatabaseSpec) -> Option<Vec<SecretFile>> {
    let app = account_name(&spec.name, Account::App);
    let app_password = spec.app_password.expose();
    let admin_password = spec.admin_password.expose();
    let file = |path: &'static str, uid: u32, gid: u32, content: Zeroizing<Vec<u8>>| SecretFile {
        path,
        uid,
        gid,
        content,
    };
    let bytes = |v: &str| Zeroizing::new(v.as_bytes().to_vec());
    match spec.engine {
        Engine::Postgresql => {
            let app_verifier = scram::new_verifier(app_password)?;
            let replication_verifier = match &spec.replication_password {
                Some(p) => Some(scram::new_verifier(p.expose())?),
                None => None,
            };
            Some(vec![
                file(
                    POSTGRES_ADMIN_FILE,
                    POSTGRES_UID,
                    POSTGRES_GID,
                    bytes(admin_password),
                ),
                file(
                    POSTGRES_INIT_FILE,
                    POSTGRES_UID,
                    POSTGRES_GID,
                    postgres_init_script(
                        &app,
                        &app_verifier,
                        replication_verifier.as_deref().map(|v| v.as_str()),
                    ),
                ),
            ])
        }
        Engine::Mysql => Some(vec![
            file(
                ADMIN_PASSWORD_FILE,
                MYSQL_UID,
                MYSQL_GID,
                bytes(admin_password),
            ),
            file(APP_PASSWORD_FILE, MYSQL_UID, MYSQL_GID, bytes(app_password)),
            file(
                MYSQL_ADMIN_CNF,
                MYSQL_UID,
                MYSQL_GID,
                mysql_admin_cnf(admin_password),
            ),
            file(
                MYSQL_INIT_FILE,
                MYSQL_UID,
                MYSQL_GID,
                mysql_init_script(&app),
            ),
        ]),
        Engine::Mariadb => Some(vec![
            file(
                MARIADB_ADMIN_HASH_FILE,
                MYSQL_UID,
                MYSQL_GID,
                mariadb_native_hash(admin_password),
            ),
            file(
                MARIADB_APP_HASH_FILE,
                MYSQL_UID,
                MYSQL_GID,
                mariadb_native_hash(app_password),
            ),
            file(
                MYSQL_ADMIN_CNF,
                MYSQL_UID,
                MYSQL_GID,
                mysql_admin_cnf(admin_password),
            ),
        ]),
        Engine::Mongodb => Some(vec![
            file(
                ADMIN_PASSWORD_FILE,
                MONGODB_UID,
                MONGODB_GID,
                bytes(admin_password),
            ),
            file(
                APP_PASSWORD_FILE,
                MONGODB_UID,
                MONGODB_GID,
                bytes(app_password),
            ),
            file(
                MONGODB_INIT_FILE,
                MONGODB_UID,
                MONGODB_GID,
                mongodb_init_script(&app),
            ),
            file(
                MONGOSH_CONF_FILE,
                MONGODB_UID,
                MONGODB_GID,
                bytes(MONGOSH_CONF),
            ),
        ]),
        Engine::Redis => Some(vec![
            file(REDIS_CONF_FILE, REDIS_UID, REDIS_GID, bytes(REDIS_CONF)),
            file(
                REDIS_ACL_FILE,
                REDIS_UID,
                REDIS_GID,
                redis_acl(&app, app_password, admin_password),
            ),
        ]),
    }
}

/// Connexion de `mongosh` au moteur en `ciphera_admin` (boucle locale,
/// mot de passe lu du fichier depose) ; `appName` distingue la mesure des
/// clients.
macro_rules! mongo_admin {
    () => {
        "const a = new Mongo('mongodb://127.0.0.1:27017/?directConnection=true\
         &appName=ciphera-agent&serverSelectionTimeoutMS=5000').getDB('admin'); \
         a.auth('ciphera_admin', require('fs').readFileSync('/run/ciphera/admin_password', \
         'utf8')); "
    };
}

/// Prete : le serveur final repond et applique l'authentification (le
/// serveur temporaire de l'initialisation tourne sans `--auth`), sinon
/// code 1 (on attend) ; initialisation complete (`ciphera_admin` limite a
/// la boucle locale, compte application cree : deux comptes en tout),
/// sinon `MONGODB_INCOMPLETE_EXIT` (la base echoue).
const MONGODB_READY: &str = concat!(
    mongo_admin!(),
    "const o = a.adminCommand({ getCmdLineOpts: 1 }); \
     if (!(o.parsed && o.parsed.security && o.parsed.security.authorization === \
     'enabled')) { quit(1); } \
     const u = a.getUser('ciphera_admin', { showAuthenticationRestrictions: true }); \
     if (!u || JSON.stringify(u.authenticationRestrictions) !== \
     '[{\"clientSource\":[\"127.0.0.1\"]}]' || \
     a.getCollection('system.users').countDocuments({}) !== 2) { quit(3); }"
);

/// Connexions des clients, la mesure exclue (par son `appName`).
const MONGODB_CONNECTIONS: &str = concat!(
    mongo_admin!(),
    "const n = a.aggregate([{ $currentOp: { allUsers: true, idleConnections: true } }, \
     { $match: { client: { $exists: true }, appName: { $ne: 'ciphera-agent' } } }, \
     { $count: 'n' }]).toArray(); print(n.length ? n[0].n : 0);"
);

/// Mot de passe administration de Redis pour `--askpass` : sur stdin, une
/// ligne (efface a la liberation).
fn redis_askpass(spec: &DatabaseSpec) -> Zeroizing<Vec<u8>> {
    let password = spec.admin_password.expose();
    let mut stdin = Zeroizing::new(Vec::with_capacity(password.len() + 1));
    stdin.extend_from_slice(password.as_bytes());
    stdin.push(b'\n');
    stdin
}

fn plan(user: &'static str, argv: &'static [&'static str]) -> ExecPlan {
    ExecPlan {
        user,
        argv,
        stdin: Zeroizing::new(Vec::new()),
    }
}

/// Garde « prete » de MySQL : root authentifie par la socket (son mot de
/// passe est la premiere operation du script), serveur en reseau (le
/// serveur temporaire tourne en `--skip-networking`) et compte application
/// cree (seul compte `%` : root est local, les comptes internes aussi).
/// Sinon, une sous-requete a deux lignes fait echouer le client.
const MYSQL_READY: &str = "--execute=DO IF(@@skip_networking = 0 AND (SELECT COUNT(*) FROM \
     mysql.user WHERE host = '%') = 1, 0, (SELECT 1 UNION SELECT 2))";
/// Meme garde chez MariaDB, qui n'evalue pas cette sous-requete : `SIGNAL`
/// dans un bloc anonyme (`--delimiter=//` pour garder les `;` du bloc).
const MARIADB_READY: &str = "--execute=BEGIN NOT ATOMIC IF NOT (@@skip_networking = 0 AND \
     (SELECT COUNT(*) FROM mysql.user WHERE host = '%') = 1) THEN SIGNAL SQLSTATE '45000'; \
     END IF; END";

/// Code de sortie de `ready` qui signale une initialisation incomplete :
/// elle ne sera jamais rejouee, la base echoue sans attendre.
pub fn init_incomplete(engine: Engine, exit_code: i64) -> bool {
    engine == Engine::Mongodb && exit_code == MONGODB_INCOMPLETE_EXIT
}

/// Base prete, et jamais le serveur temporaire de l'initialisation :
/// - PostgreSQL : connexion TCP acceptee (le serveur temporaire n'ecoute
///   que sur la socket) ;
/// - MySQL et MariaDB : `MYSQL_READY`, `MARIADB_READY` ;
/// - MongoDB : `MONGODB_READY` ;
/// - Redis : `PING` en `ciphera_admin` ; `-e` donne un code de sortie non
///   nul sur une erreur (chargement, mot de passe refuse).
pub fn ready(spec: &DatabaseSpec) -> Option<ExecPlan> {
    Some(match spec.engine {
        Engine::Postgresql => plan(
            POSTGRES_USER,
            &[
                "pg_isready",
                "-q",
                "-h",
                "127.0.0.1",
                "-p",
                "5432",
                "-U",
                "ciphera_admin",
                "-d",
                "ciphera_admin",
            ],
        ),
        Engine::Mysql => plan(
            MYSQL_USER,
            &[
                "mysql",
                "--defaults-extra-file=/run/ciphera/admin.cnf",
                "--batch",
                "--skip-column-names",
                "--connect-timeout=5",
                MYSQL_READY,
            ],
        ),
        Engine::Mariadb => plan(
            MYSQL_USER,
            &[
                "mariadb",
                "--defaults-extra-file=/run/ciphera/admin.cnf",
                "--batch",
                "--skip-column-names",
                "--connect-timeout=5",
                "--delimiter=//",
                MARIADB_READY,
            ],
        ),
        Engine::Mongodb => plan(
            MONGODB_USER,
            &[
                "mongosh",
                "--quiet",
                "--nodb",
                "--norc",
                "--eval",
                MONGODB_READY,
            ],
        ),
        Engine::Redis => ExecPlan {
            stdin: redis_askpass(spec),
            ..plan(
                REDIS_USER,
                &[
                    "redis-cli",
                    "-e",
                    "--no-auth-warning",
                    "--user",
                    "ciphera_admin",
                    "--askpass",
                    "PING",
                ],
            )
        },
    })
}

/// Rotation de MongoDB : lit le nom du compte puis le nouveau mot de passe
/// sur stdin (une ligne chacun), et les applique par `updateUser` (le moteur
/// caviarde `pwd` dans ses journaux). Sans secret.
const MONGODB_ROTATE: &str = concat!(
    mongo_admin!(),
    "const [u, p] = require('fs').readFileSync(0, 'utf8').split('\\n'); \
     a.getSiblingDB(u).updateUser(u, { pwd: p });"
);

/// Argv des instructions de rotation, par moteur : fixes, sans shell ; le
/// nom du compte et l'instruction passent par stdin.
/// `psql` d'administration (`ciphera_admin`, socket locale), instructions
/// sur stdin, arret a la premiere erreur (code 3).
pub const POSTGRES_SQL_ARGV: &[&str] = &[
    "psql",
    "-X",
    "-q",
    "-v",
    "ON_ERROR_STOP=1",
    "-h",
    POSTGRES_SOCKET_DIR,
    "-U",
    "ciphera_admin",
    "-d",
    "ciphera_admin",
];
pub const POSTGRES_ROTATE_ARGV: &[&str] = POSTGRES_SQL_ARGV;
pub const MYSQL_ROTATE_ARGV: &[&str] = &[
    "mysql",
    "--defaults-extra-file=/run/ciphera/admin.cnf",
    "--batch",
    "--connect-timeout=5",
];
pub const MARIADB_ROTATE_ARGV: &[&str] = &[
    "mariadb",
    "--defaults-extra-file=/run/ciphera/admin.cnf",
    "--batch",
    "--connect-timeout=5",
];
pub const MONGODB_ROTATE_ARGV: &[&str] = &[
    "mongosh",
    "--quiet",
    "--nodb",
    "--norc",
    "--eval",
    MONGODB_ROTATE,
];
/// Redis : protocole en ligne sur stdin (`AUTH` puis `ACL SETUSER`) ;
/// `--pipe` sort avec un code non nul a la moindre erreur (mot de passe
/// administration refuse, instruction refusee), contrairement au mode
/// interactif.
pub const REDIS_ROTATE_ARGV: &[&str] = &["redis-cli", "--pipe"];

/// Delai laisse au moteur pour une instruction de rotation (verrou
/// attendu) : le serveur l'abandonne avant le delai de l'exec.
const ROTATE_LOCK_TIMEOUT_SECS: &str = "10";

/// Instruction idempotente qui donne `password` au compte application,
/// rejouable telle quelle ; `None` si l'aleatoire du systeme manque (sel
/// SCRAM). Argv fixe ; le nom du compte, l'instruction et le secret passent
/// par stdin (efface a sa liberation), jamais par l'argv ni l'environnement :
/// - PostgreSQL : `ALTER ROLE … PASSWORD '<verificateur SCRAM>'` (sel neuf,
///   4096 iterations ; journalisation des instructions coupee pour la
///   session) ;
/// - MySQL : `ALTER USER '<app>'@'%' IDENTIFIED BY '<mdp>'` (le moteur ne
///   l'ecrit ni dans ses journaux ni, `sql_log_bin = 0`, dans le binlog) ;
/// - MariaDB : meme instruction, avec l'empreinte `mysql_native_password`
///   (`IDENTIFIED BY PASSWORD`) : le clair n'entre pas dans le conteneur ;
/// - MongoDB : `updateUser` (`MONGODB_ROTATE`) ;
/// - Redis : `ACL SETUSER <app> resetpass #<sha256>`, en `ciphera_admin`.
///
/// Les fichiers deposes (ACL de Redis, empreintes…) sont redeposes apres,
/// par le runner.
pub fn rotate(spec: &DatabaseSpec, password: &str) -> Option<ExecPlan> {
    let app = account_name(&spec.name, Account::App);
    let mut stdin = Zeroizing::new(Vec::with_capacity(512 + password.len()));
    let mut push = |parts: &[&[u8]]| {
        for p in parts {
            stdin.extend_from_slice(p);
        }
    };
    let (user, argv): (&'static str, &'static [&'static str]) = match spec.engine {
        Engine::Postgresql => {
            let verifier = scram::new_verifier(password)?;
            push(&[
                b"SET log_statement = 'none';\n\
                  SET log_min_error_statement = 'panic';\n\
                  SET log_min_duration_statement = -1;\n\
                  SET lock_timeout = '",
                ROTATE_LOCK_TIMEOUT_SECS.as_bytes(),
                b"s';\nALTER ROLE \"",
                app.as_bytes(),
                b"\" PASSWORD '",
                verifier.as_bytes(),
                b"';\n",
            ]);
            (POSTGRES_USER, POSTGRES_ROTATE_ARGV)
        }
        Engine::Mysql | Engine::Mariadb => {
            let mariadb = spec.engine == Engine::Mariadb;
            push(&[
                b"SET SESSION sql_log_bin = 0;\nSET SESSION lock_wait_timeout = ",
                ROTATE_LOCK_TIMEOUT_SECS.as_bytes(),
                b";\nALTER USER '",
                app.as_bytes(),
                b"'@'%' IDENTIFIED BY ",
            ]);
            if mariadb {
                let hash = mariadb_native_hash(password);
                push(&[b"PASSWORD '", hash.as_slice(), b"';\n"]);
                (MYSQL_USER, MARIADB_ROTATE_ARGV)
            } else {
                push(&[b"'", password.as_bytes(), b"';\n"]);
                (MYSQL_USER, MYSQL_ROTATE_ARGV)
            }
        }
        Engine::Mongodb => {
            push(&[app.as_bytes(), b"\n", password.as_bytes()]);
            (MONGODB_USER, MONGODB_ROTATE_ARGV)
        }
        Engine::Redis => {
            let mut hash = Zeroizing::new(Vec::with_capacity(64));
            push_hex(
                &mut hash,
                digest(&SHA256, password.as_bytes()).as_ref(),
                false,
            );
            push(&[
                b"AUTH ciphera_admin ",
                spec.admin_password.expose().as_bytes(),
                b"\r\nACL SETUSER ",
                app.as_bytes(),
                b" resetpass #",
                hash.as_slice(),
                b"\r\n",
            ]);
            (REDIS_USER, REDIS_ROTATE_ARGV)
        }
    };
    Some(ExecPlan { user, argv, stdin })
}

/// Code de sortie de l'instruction de rotation qui prouve un refus du
/// moteur, donc une instruction certainement pas appliquee : `psql -v
/// ON_ERROR_STOP=1` sort avec 3 sur une erreur du script (instruction
/// refusee, `lock_timeout` atteint), et avec 2 sur une connexion perdue
/// (verifie sur l'image epinglee). Les autres clients ne distinguent pas ces
/// cas : leur code non nul reste une issue inconnue.
pub fn certainly_refused(engine: Engine, exit_code: i64) -> bool {
    engine == Engine::Postgresql && exit_code == 3
}

/// Requete fixe des connexions de MySQL et MariaDB : sessions hors fils
/// internes (`Daemon`), celle de la mesure comprise.
const MYSQL_CONNECTIONS: &str =
    "--execute=SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE COMMAND <> 'Daemon'";

/// Connexions actives des clients ; sortie lue par `parse_connections`.
/// Requetes fixes, sans secret, dans l'argv : la mesure ne depend pas de la
/// fermeture de stdin (sauf Redis, qui y lit son mot de passe).
pub fn connections(spec: &DatabaseSpec) -> Option<ExecPlan> {
    Some(match spec.engine {
        Engine::Postgresql => plan(
            POSTGRES_USER,
            &[
                "psql",
                "-X",
                "-q",
                "-A",
                "-t",
                "-v",
                "ON_ERROR_STOP=1",
                "-h",
                POSTGRES_SOCKET_DIR,
                "-U",
                "ciphera_admin",
                "-d",
                "ciphera_admin",
                "-c",
                "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend';",
            ],
        ),
        Engine::Mysql => plan(
            MYSQL_USER,
            &[
                "mysql",
                "--defaults-extra-file=/run/ciphera/admin.cnf",
                "--batch",
                "--skip-column-names",
                MYSQL_CONNECTIONS,
            ],
        ),
        Engine::Mariadb => plan(
            MYSQL_USER,
            &[
                "mariadb",
                "--defaults-extra-file=/run/ciphera/admin.cnf",
                "--batch",
                "--skip-column-names",
                MYSQL_CONNECTIONS,
            ],
        ),
        Engine::Mongodb => plan(
            MONGODB_USER,
            &[
                "mongosh",
                "--quiet",
                "--nodb",
                "--norc",
                "--eval",
                MONGODB_CONNECTIONS,
            ],
        ),
        Engine::Redis => ExecPlan {
            stdin: redis_askpass(spec),
            ..plan(
                REDIS_USER,
                &[
                    "redis-cli",
                    "-e",
                    "--no-auth-warning",
                    "--user",
                    "ciphera_admin",
                    "--askpass",
                    "INFO",
                    "clients",
                ],
            )
        },
    })
}

/// Nombre de connexions des clients d'apres la sortie de `connections`,
/// celle de la mesure retiree ; `None` sur une sortie inattendue.
pub fn parse_connections(engine: Engine, out: &[u8]) -> Option<u32> {
    let own = |n: u64| u32::try_from(n.saturating_sub(1)).unwrap_or(u32::MAX);
    match engine {
        Engine::Postgresql | Engine::Mysql | Engine::Mariadb => parse_count(out).map(own),
        // La mesure s'exclut elle-meme (`appName`).
        Engine::Mongodb => parse_count(out).map(|n| u32::try_from(n).unwrap_or(u32::MAX)),
        Engine::Redis => std::str::from_utf8(out)
            .ok()?
            .lines()
            .find_map(|l| l.trim_end().strip_prefix("connected_clients:"))?
            .parse()
            .ok()
            .map(own),
    }
}

/// Dossier des donnees, mesure par `du -sb` (`size`).
pub fn data_dir(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgresql => POSTGRES_DATA_DIR,
        Engine::Mysql | Engine::Mariadb => MYSQL_DATA_DIR,
        Engine::Mongodb => MONGODB_DATA_DIR,
        Engine::Redis => REDIS_DATA_DIR,
    }
}

/// Taille des donnees (`du -sb <data_dir>`), par moteur : argv fixe, en
/// tant que le compte du moteur.
pub fn size(engine: Engine) -> Option<ExecPlan> {
    Some(match engine {
        Engine::Postgresql => plan(POSTGRES_USER, &["du", "-sb", POSTGRES_DATA_DIR]),
        Engine::Mysql | Engine::Mariadb => plan(MYSQL_USER, &["du", "-sb", MYSQL_DATA_DIR]),
        Engine::Mongodb => plan(MONGODB_USER, &["du", "-sb", MONGODB_DATA_DIR]),
        Engine::Redis => plan(REDIS_USER, &["du", "-sb", REDIS_DATA_DIR]),
    })
}

/// Premier entier de la sortie d'une mesure (`du -sb` : `<octets>\t<chemin>`).
pub fn parse_count(out: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(out).ok()?;
    text.split_whitespace().next()?.parse().ok()
}
