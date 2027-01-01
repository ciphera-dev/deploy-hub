//! Tout ce qui depend du moteur : conteneur, fichiers secrets deposes,
//! commandes d'exec (argv fixes, jamais `sh -c`), dossier des donnees.
//! PostgreSQL seulement dans cette version ; les autres moteurs sont
//! refuses par `supported` (message fixe).

use proto::DatabaseSpec;
use shared::databases::{Account, Engine, account_name, host};
use zeroize::Zeroizing;

use super::scram;
use crate::docker::{
    APP_PIDS_LIMIT, AppLimits, ContainerSpec, DATABASE_LABEL, DATABASE_ROLE, MountSpec, ROLE_LABEL,
    SecretFile, database_container, database_network, database_volume, scope_labels,
};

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

/// Moteurs pris en charge par cet agent.
pub fn supported(engine: Engine) -> bool {
    engine == Engine::Postgresql
}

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
pub const POSTGRES_ADMIN_FILE: &str = "run/ciphera/admin_password";
/// Script d'initialisation (lu par l'entrypoint au premier demarrage
/// seulement, source en tant que `postgres`).
pub const POSTGRES_INIT_FILE: &str = "docker-entrypoint-initdb.d/10-ciphera.sh";
/// Socket locale de PostgreSQL dans le conteneur.
pub const POSTGRES_SOCKET_DIR: &str = "/var/run/postgresql";
/// `pg_hba.conf` entier, dans l'ordre : socket locale sans mot de passe (les
/// execs de l'agent), compte administration jamais joignable par le reseau,
/// replication sur le reseau de la base, tout le reste en SCRAM.
pub const POSTGRES_HBA: &str = "local all all trust\n\
host all ciphera_admin all reject\n\
host replication ciphera_replication samenet scram-sha-256\n\
host all all all scram-sha-256\n";

/// Conteneur de la base (`replica` : `None` pour le primaire) : image du
/// catalogue, seul reseau celui de la base (alias `<nom>.db.internal`),
/// aucun port publie, volume nomme sur le dossier des donnees,
/// `cap_drop: ALL` puis les capacites de l'entrypoint, `no-new-privileges`,
/// limites des applications. Environnement public seulement (noms de comptes
/// et chemins des fichiers deposes) : aucun mot de passe.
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
    let (env, caps, target) = match spec.engine {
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
            POSTGRES_CAPS.as_slice(),
            POSTGRES_DATA_DIR,
        ),
        // Refuses avant (`supported`) : conteneur sans capacite ni
        // environnement, jamais cree.
        _ => (Vec::new(), [].as_slice(), "/data"),
    };
    ContainerSpec {
        name: database_container(id, replica),
        image: spec.image.0.clone(),
        network: database_network(id),
        cmd: Vec::new(),
        env,
        env_is_public: true,
        user: None,
        mounts: vec![MountSpec::Volume {
            name: database_volume(id, replica),
            target: target.to_string(),
        }],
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

/// Fichiers secrets a deposer avant chaque demarrage d'un conteneur neuf
/// (0400, compte du moteur) ; `None` si l'aleatoire du systeme manque (sel
/// des verificateurs).
pub fn secret_files(spec: &DatabaseSpec) -> Option<Vec<SecretFile>> {
    match spec.engine {
        Engine::Postgresql => {
            let app = account_name(&spec.name, Account::App);
            let app_verifier = scram::new_verifier(spec.app_password.expose())?;
            let replication_verifier = match &spec.replication_password {
                Some(p) => Some(scram::new_verifier(p.expose())?),
                None => None,
            };
            Some(vec![
                SecretFile {
                    path: POSTGRES_ADMIN_FILE,
                    uid: POSTGRES_UID,
                    gid: POSTGRES_GID,
                    content: Zeroizing::new(spec.admin_password.expose().as_bytes().to_vec()),
                },
                SecretFile {
                    path: POSTGRES_INIT_FILE,
                    uid: POSTGRES_UID,
                    gid: POSTGRES_GID,
                    content: postgres_init_script(
                        &app,
                        &app_verifier,
                        replication_verifier.as_deref().map(|v| v.as_str()),
                    ),
                },
            ])
        }
        _ => None,
    }
}

/// Base prete : PostgreSQL accepte les connexions par TCP (pas le serveur
/// temporaire de l'initialisation, qui n'ecoute que sur la socket).
pub fn ready(engine: Engine) -> Option<ExecPlan> {
    match engine {
        Engine::Postgresql => Some(ExecPlan {
            user: POSTGRES_USER,
            argv: &[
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
            stdin: Zeroizing::new(Vec::new()),
        }),
        _ => None,
    }
}

/// Connexions actives des clients (celle de la mesure comprise : l'appelant
/// la retire). Sortie : un entier seul. Requete fixe, sans secret, passee
/// par `-c` : la mesure ne depend pas de la fermeture de stdin.
pub fn connections(engine: Engine) -> Option<ExecPlan> {
    match engine {
        Engine::Postgresql => Some(ExecPlan {
            user: POSTGRES_USER,
            argv: &[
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
            stdin: Zeroizing::new(Vec::new()),
        }),
        _ => None,
    }
}

/// Dossier des donnees, mesure par `du -sb` (`SIZE_ARGV`).
pub fn data_dir(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgresql => POSTGRES_DATA_DIR,
        _ => "/data",
    }
}

/// Taille des donnees (`du -sb <data_dir>`), par moteur : argv fixe.
pub fn size(engine: Engine) -> Option<ExecPlan> {
    match engine {
        Engine::Postgresql => Some(ExecPlan {
            user: POSTGRES_USER,
            argv: &["du", "-sb", POSTGRES_DATA_DIR],
            stdin: Zeroizing::new(Vec::new()),
        }),
        _ => None,
    }
}

/// Premier entier de la sortie d'une mesure (`du -sb` : `<octets>\t<chemin>`).
pub fn parse_count(out: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(out).ok()?;
    text.split_whitespace().next()?.parse().ok()
}
