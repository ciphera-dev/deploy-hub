//! Catalogue des bases de donnees managees, commun au plan de controle et a
//! l'agent : moteurs, versions proposees, images epinglees par digest, regles
//! de noms, noms des comptes, alias reseau et URL de connexion.
//!
//! Chaque image est lue d'un fichier `deploy/databases/<moteur>-<version>.digest`
//! (une ligne `docker.io/library/<depot>:<tag>@sha256:<64 hex>`) compile dans
//! ce module : l'agent refuse toute image hors de ce catalogue
//! ([`in_catalog`]).

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Moteur d'une base managee.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    Postgresql,
    Mysql,
    Mariadb,
    Mongodb,
    Redis,
}

/// Compte d'une base : application (revele a l'utilisateur), administration
/// (agent seulement, jamais revele), replication (PostgreSQL).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Account {
    App,
    Admin,
    Replication,
}

/// Version proposee d'un moteur et son image epinglee par digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineVersion {
    pub version: &'static str,
    pub image: &'static str,
}

/// Ligne d'un fichier `.digest`, sans le saut de ligne final.
const fn pinned(line: &'static str) -> &'static str {
    line.trim_ascii_end()
}

const POSTGRESQL: [EngineVersion; 2] = [
    EngineVersion {
        version: "17",
        image: pinned(include_str!(
            "../../../deploy/databases/postgresql-17.digest"
        )),
    },
    EngineVersion {
        version: "16",
        image: pinned(include_str!(
            "../../../deploy/databases/postgresql-16.digest"
        )),
    },
];
const MYSQL: [EngineVersion; 1] = [EngineVersion {
    version: "8.4",
    image: pinned(include_str!("../../../deploy/databases/mysql-8.4.digest")),
}];
const MARIADB: [EngineVersion; 2] = [
    EngineVersion {
        version: "11.4",
        image: pinned(include_str!(
            "../../../deploy/databases/mariadb-11.4.digest"
        )),
    },
    EngineVersion {
        version: "10.11",
        image: pinned(include_str!(
            "../../../deploy/databases/mariadb-10.11.digest"
        )),
    },
];
const MONGODB: [EngineVersion; 2] = [
    EngineVersion {
        version: "8.0",
        image: pinned(include_str!("../../../deploy/databases/mongodb-8.0.digest")),
    },
    EngineVersion {
        version: "7.0",
        image: pinned(include_str!("../../../deploy/databases/mongodb-7.0.digest")),
    },
];
const REDIS: [EngineVersion; 1] = [EngineVersion {
    version: "8",
    image: pinned(include_str!("../../../deploy/databases/redis-8.digest")),
}];

impl Engine {
    pub const ALL: [Engine; 5] = [
        Engine::Postgresql,
        Engine::Mysql,
        Engine::Mariadb,
        Engine::Mongodb,
        Engine::Redis,
    ];

    /// Nom stable (API, base, protocole) : `postgresql`, `mysql`, `mariadb`,
    /// `mongodb`, `redis`.
    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Postgresql => "postgresql",
            Engine::Mysql => "mysql",
            Engine::Mariadb => "mariadb",
            Engine::Mongodb => "mongodb",
            Engine::Redis => "redis",
        }
    }

    /// Inverse exact de [`Engine::as_str`] (minuscules seulement).
    pub fn parse(s: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.as_str() == s)
    }

    /// Nom affiche dans le panneau.
    pub fn label(self) -> &'static str {
        match self {
            Engine::Postgresql => "PostgreSQL",
            Engine::Mysql => "MySQL",
            Engine::Mariadb => "MariaDB",
            Engine::Mongodb => "MongoDB",
            Engine::Redis => "Redis",
        }
    }

    /// Port d'ecoute du moteur dans son conteneur (jamais publie).
    pub fn port(self) -> u16 {
        match self {
            Engine::Postgresql => 5432,
            Engine::Mysql | Engine::Mariadb => 3306,
            Engine::Mongodb => 27017,
            Engine::Redis => 6379,
        }
    }

    /// Schema de l'URL de connexion.
    pub fn scheme(self) -> &'static str {
        match self {
            Engine::Postgresql => "postgres",
            Engine::Mysql | Engine::Mariadb => "mysql",
            Engine::Mongodb => "mongodb",
            Engine::Redis => "redis",
        }
    }

    /// Variable injectee par defaut dans l'environnement lie.
    pub fn default_variable(self) -> &'static str {
        match self {
            Engine::Redis => "REDIS_URL",
            _ => "DATABASE_URL",
        }
    }

    /// Plafond de connexions par defaut du moteur, quand il en a un fixe
    /// (MongoDB n'en a pas : il depend des descripteurs du systeme).
    pub fn max_connections(self) -> Option<u32> {
        match self {
            Engine::Postgresql => Some(100),
            Engine::Mysql | Engine::Mariadb => Some(151),
            Engine::Mongodb => None,
            Engine::Redis => Some(10000),
        }
    }

    /// Versions proposees, la plus recente d'abord.
    pub fn versions(self) -> &'static [EngineVersion] {
        match self {
            Engine::Postgresql => &POSTGRESQL,
            Engine::Mysql => &MYSQL,
            Engine::Mariadb => &MARIADB,
            Engine::Mongodb => &MONGODB,
            Engine::Redis => &REDIS,
        }
    }

    /// Replicas en lecture : PostgreSQL seulement.
    pub fn supports_replicas(self) -> bool {
        self == Engine::Postgresql
    }
}

/// Replicas en lecture au plus par base.
pub const MAX_REPLICAS: u8 = 3;
/// Tailles de stockage proposees (indicatives, sans quota dur).
pub const STORAGE_CHOICES_GB: [u32; 5] = [10, 20, 50, 100, 200];
/// Seuil de l'etat « stockage presque plein ».
pub const STORAGE_WARN_PERCENT: u8 = 85;
/// Longueur maximale d'un nom de base.
pub const MAX_NAME_LEN: usize = 31;

/// Longueur maximale d'un nom derive, pour laisser la place au suffixe
/// d'unicite (`-2`…`-99`).
const MAX_DERIVED_LEN: usize = 28;

/// Prefixes refuses : conteneurs et comptes de Ciphera, noms internes de
/// PostgreSQL.
const RESERVED_PREFIXES: [&str; 2] = ["ciphera", "pg-"];

/// Noms reserves par les moteurs (bases et comptes systeme).
const RESERVED_NAMES: [&str; 14] = [
    "postgres",
    "public",
    "none",
    "template0",
    "template1",
    "admin",
    "local",
    "config",
    "mysql",
    "sys",
    "root",
    "default",
    "information-schema",
    "performance-schema",
];

/// Image epinglee d'une version proposee.
pub fn image_for(engine: Engine, version: &str) -> Option<&'static str> {
    engine
        .versions()
        .iter()
        .find(|v| v.version == version)
        .map(|v| v.image)
}

/// Image du catalogue, a l'octet pres (registre, tag et digest compris).
pub fn in_catalog(image: &str) -> bool {
    Engine::ALL
        .into_iter()
        .flat_map(|e| e.versions())
        .any(|v| v.image == image)
}

fn is_reserved(name: &str) -> bool {
    RESERVED_PREFIXES.iter().any(|p| name.starts_with(p))
        || RESERVED_NAMES.contains(&name)
        || is_replica_alias(name)
}

/// `<nom>-r<chiffres>` : forme de l'alias d'un replica ([`replica_host`]).
/// Une base de ce nom prendrait l'adresse d'un replica d'une autre base sur
/// un reseau partage : nom reserve a la creation (Q18c S2).
fn is_replica_alias(name: &str) -> bool {
    name.rsplit_once('-').is_some_and(|(head, tail)| {
        !head.is_empty()
            && tail
                .strip_prefix('r')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Forme d'un nom de base : `^[a-z][a-z0-9-]{1,30}$`, sans `-` final ni
/// `--`. C'est ce qui protege les instructions du moteur ; verifiee a la
/// reception des ordres (`proto`), sans la liste des noms reserves, qui
/// evolue et reste une regle de creation ([`valid_name`]).
pub fn valid_name_shape(name: &str) -> bool {
    let bytes = name.as_bytes();
    (2..=MAX_NAME_LEN).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// Nom acceptable a la creation : [`valid_name_shape`], hors prefixes et
/// noms reserves (D17) et hors alias de replica (`<nom>-r<chiffres>`).
pub fn valid_name(name: &str) -> bool {
    valid_name_shape(name) && !is_reserved(name)
}

/// Nom automatique d'une base creee pour un projet, toujours accepte par
/// [`valid_name`] et de 28 caracteres au plus : `<projet>-db`, prefixe de
/// `db-` s'il ne commence pas par une lettre, puis de `app-` s'il est
/// reserve, `--` reduit a `-`, coupe a 28 caracteres sans `-` final (ni
/// chiffres finaux qui en feraient un alias de replica, `-r<chiffres>`). Un
/// caractere hors `[a-z0-9-]` (nom de projet deja valide en pratique)
/// devient `-`.
pub fn derived_name(project: &str) -> String {
    let mut name: String = project
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '-'
            }
        })
        .collect();
    name.push_str("-db");
    if !name.as_bytes()[0].is_ascii_lowercase() {
        name.insert_str(0, "db-");
    }
    if is_reserved(&name) {
        name.insert_str(0, "app-");
    }
    while name.contains("--") {
        name = name.replace("--", "-");
    }
    name.truncate(MAX_DERIVED_LEN);
    while name.ends_with('-') || is_replica_alias(&name) {
        name.pop();
    }
    name
}

/// Nom d'un compte : application = nom de la base avec `_` a la place de
/// `-` ; administration et replication = comptes fixes de Ciphera.
pub fn account_name(name: &str, account: Account) -> String {
    match account {
        Account::App => name.replace('-', "_"),
        Account::Admin => "ciphera_admin".to_owned(),
        Account::Replication => "ciphera_replication".to_owned(),
    }
}

/// Alias de la base sur son reseau : `<nom>.db.internal`.
pub fn host(name: &str) -> String {
    format!("{name}.db.internal")
}

/// Alias d'un replica : `<nom>-r<index>.db.internal`.
pub fn replica_host(name: &str, index: u8) -> String {
    format!("{name}-r{index}.db.internal")
}

/// Mot de passe genere par Ciphera : `[A-Za-z0-9]{32,64}`.
pub fn valid_password(p: &str) -> bool {
    (32..=64).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Ajoute `value` encode en pourcentage (tout sauf les caracteres non
/// reserves de la RFC 3986) sans reallouer `out` au-dela de sa capacite.
fn push_encoded(out: &mut String, value: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
}

/// URL de connexion du compte application, effacee de la memoire a sa
/// liberation. Utilisateur et mot de passe sont encodes en pourcentage.
pub fn connection_url(engine: Engine, name: &str, password: &str, host: &str) -> Zeroizing<String> {
    let user = account_name(name, Account::App);
    // Capacite suffisante d'emblee : aucune copie partielle du mot de passe
    // ne reste dans un tampon abandonne par une reallocation.
    let capacity = engine.scheme().len()
        + 3
        + 3 * user.len()
        + 1
        + 3 * password.len()
        + 1
        + host.len()
        + 6
        + 2 * (1 + 3 * user.len())
        + "?authSource=".len();
    let mut url = Zeroizing::new(String::with_capacity(capacity));
    url.push_str(engine.scheme());
    url.push_str("://");
    push_encoded(&mut url, &user);
    url.push(':');
    push_encoded(&mut url, password);
    url.push('@');
    url.push_str(host);
    url.push(':');
    url.push_str(&engine.port().to_string());
    match engine {
        Engine::Postgresql | Engine::Mysql | Engine::Mariadb => {
            url.push('/');
            push_encoded(&mut url, &user);
        }
        Engine::Mongodb => {
            url.push('/');
            push_encoded(&mut url, &user);
            url.push_str("?authSource=");
            push_encoded(&mut url, &user);
        }
        Engine::Redis => url.push_str("/0"),
    }
    debug_assert!(url.len() <= capacity);
    url
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    // Mots de passe d'essai assembles a l'execution : aucun litteral ne sert
    // directement de mot de passe.
    static SIMPLE_PASSWORD: LazyLock<String> = LazyLock::new(|| ["Abc", "123"].concat());
    static RESERVED_CHARS_PASSWORD: LazyLock<String> =
        LazyLock::new(|| ["p", "@", "ss", "/", "word", ":"].concat());
    static SPECIAL_CHARS_PASSWORD: LazyLock<String> =
        LazyLock::new(|| ["a", " ", "b", "%?#&=+"].concat());

    /// Depot Docker Hub attendu pour chaque moteur.
    fn repository(engine: Engine) -> &'static str {
        match engine {
            Engine::Postgresql => "postgres",
            Engine::Mysql => "mysql",
            Engine::Mariadb => "mariadb",
            Engine::Mongodb => "mongo",
            Engine::Redis => "redis",
        }
    }

    #[test]
    fn every_version_is_pinned_by_digest() {
        for engine in Engine::ALL {
            assert!(!engine.versions().is_empty(), "{engine:?} sans version");
            for v in engine.versions() {
                let image = v.image;
                let rest = image
                    .strip_prefix("docker.io/library/")
                    .unwrap_or_else(|| panic!("{image} : registre inattendu"));
                let (reference, digest) = rest
                    .split_once('@')
                    .unwrap_or_else(|| panic!("{image} : pas de digest"));
                let (repo, tag) = reference
                    .split_once(':')
                    .unwrap_or_else(|| panic!("{image} : pas de tag"));
                assert_eq!(repo, repository(engine), "{image}");
                assert!(
                    tag.starts_with(&format!("{}.", v.version)),
                    "{image} : le tag ne suit pas la branche {}",
                    v.version
                );
                assert!(
                    tag.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
                    "{image} : tag flottant ou suffixe"
                );
                let hex = digest
                    .strip_prefix("sha256:")
                    .unwrap_or_else(|| panic!("{image} : digest non sha256"));
                assert_eq!(hex.len(), 64, "{image}");
                assert!(
                    hex.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "{image}"
                );
                assert_eq!(image_for(engine, v.version), Some(image));
                assert!(in_catalog(image));
            }
        }
    }

    #[test]
    fn catalog_has_the_five_engines() {
        let names: Vec<&str> = Engine::ALL.iter().map(|e| e.as_str()).collect();
        assert_eq!(
            names,
            ["postgresql", "mysql", "mariadb", "mongodb", "redis"]
        );
        for engine in Engine::ALL {
            assert_eq!(Engine::parse(engine.as_str()), Some(engine));
            assert_eq!(
                serde_json::to_string(&engine).unwrap(),
                format!("\"{}\"", engine.as_str())
            );
        }
        assert_eq!(Engine::parse("couchdb"), None);
        assert_eq!(Engine::parse("PostgreSQL"), None);
        assert_eq!(Engine::parse(""), None);

        let labels: Vec<&str> = Engine::ALL.iter().map(|e| e.label()).collect();
        assert_eq!(
            labels,
            ["PostgreSQL", "MySQL", "MariaDB", "MongoDB", "Redis"]
        );
        let ports: Vec<u16> = Engine::ALL.iter().map(|e| e.port()).collect();
        assert_eq!(ports, [5432, 3306, 3306, 27017, 6379]);
        let schemes: Vec<&str> = Engine::ALL.iter().map(|e| e.scheme()).collect();
        assert_eq!(schemes, ["postgres", "mysql", "mysql", "mongodb", "redis"]);
        let variables: Vec<&str> = Engine::ALL.iter().map(|e| e.default_variable()).collect();
        assert_eq!(
            variables,
            [
                "DATABASE_URL",
                "DATABASE_URL",
                "DATABASE_URL",
                "DATABASE_URL",
                "REDIS_URL"
            ]
        );

        let versions =
            |e: Engine| -> Vec<&str> { e.versions().iter().map(|v| v.version).collect() };
        assert_eq!(versions(Engine::Postgresql), ["17", "16"]);
        assert_eq!(versions(Engine::Mysql), ["8.4"]);
        assert_eq!(versions(Engine::Mariadb), ["11.4", "10.11"]);
        assert_eq!(versions(Engine::Mongodb), ["8.0", "7.0"]);
        assert_eq!(versions(Engine::Redis), ["8"]);

        assert_eq!(STORAGE_CHOICES_GB, [10, 20, 50, 100, 200]);
        assert_eq!(STORAGE_WARN_PERCENT, 85);
        assert_eq!(
            serde_json::to_string(&Account::Replication).unwrap(),
            "\"replication\""
        );
    }

    #[test]
    fn only_postgresql_supports_replicas() {
        for engine in Engine::ALL {
            assert_eq!(engine.supports_replicas(), engine == Engine::Postgresql);
        }
        assert_eq!(MAX_REPLICAS, 3);
    }

    #[test]
    fn name_rules() {
        assert!(valid_name("prod-main"));
        assert!(valid_name("ab"));
        assert!(valid_name(&"a".repeat(MAX_NAME_LEN)));
        for bad in [
            "1db", "a", "db-", "a--b", "Prod", "", "-ab", "a_b", "a.b", "a b", "é-db",
        ] {
            assert!(!valid_name(bad), "{bad:?} accepte");
        }
        assert!(!valid_name(&"a".repeat(32)));
    }

    #[test]
    fn name_shape_ignores_reserved_names() {
        for ok in [
            "prod-main",
            "ab",
            "postgres",
            "public",
            "ciphera-admin",
            "pg-x",
        ] {
            assert!(valid_name_shape(ok), "{ok:?} refuse");
        }
        assert!(valid_name_shape(&"a".repeat(MAX_NAME_LEN)));
        for bad in [
            "1db", "a", "db-", "a--b", "Prod", "", "-ab", "a_b", "a.b", "a b", "é-db",
        ] {
            assert!(!valid_name_shape(bad), "{bad:?} accepte");
        }
        assert!(!valid_name_shape(&"a".repeat(32)));
        assert!(!valid_name("postgres") && !valid_name("public"));
    }

    #[test]
    fn reserved_names_are_refused() {
        for reserved in [
            "ciphera-admin",
            "ciphera-replication",
            "pg-x",
            "postgres",
            "public",
            "none",
            "template0",
            "template1",
            "admin",
            "local",
            "config",
            "mysql",
            "sys",
            "root",
            "default",
            "information-schema",
            "performance-schema",
            "ciphera",
        ] {
            assert!(!valid_name(reserved), "{reserved} accepte");
        }
        // Seuls les noms exacts sont reserves, pas ce qui les contient.
        assert!(valid_name("postgres-main"));
        assert!(valid_name("my-admin"));
        assert!(valid_name("pgx"));
    }

    /// Q18c S2 : `<nom>-r<chiffres>` est l'alias d'un replica de `<nom>` :
    /// refuse a la creation, mais pas sur le fil (compatibilite Q03).
    #[test]
    fn replica_alias_names_are_reserved() {
        for taken in ["shop-r1", "a-r12", "prod-main-r3", "ab-r0"] {
            assert!(!valid_name(taken), "{taken} accepte");
            assert!(valid_name_shape(taken), "{taken} refuse sur le fil");
        }
        for ok in ["shop-r", "shop-rx1", "r1", "shop-r1x", "shop-1", "shopr1"] {
            assert!(valid_name(ok), "{ok} refuse");
        }
        assert_eq!(replica_host("shop", 1), host("shop-r1"));
    }

    #[test]
    fn auto_name_never_takes_a_replica_alias() {
        // `<projet>-db` coupe a 28 caracteres pourrait finir en `-r<n>`.
        for project in [
            format!("{}-r1", "a".repeat(25)),
            format!("{}-r12", "a".repeat(24)),
            format!("{}-r1-x", "b".repeat(23)),
        ] {
            let derived = derived_name(&project);
            assert!(valid_name(&derived), "{project:?} -> {derived:?}");
            assert!(derived.len() <= 28, "{project:?} -> {derived:?}");
        }
    }

    #[test]
    fn auto_name_avoids_reserved_and_invalid() {
        assert_eq!(derived_name("pg"), "app-pg-db");
        assert_eq!(derived_name("9lives"), "db-9lives-db");
        assert_eq!(derived_name("a--b"), "a-b-db");
        assert_eq!(derived_name("shop"), "shop-db");
        assert_eq!(derived_name("ciphera-site"), "app-ciphera-site-db");

        let long = format!("a{}", "-b".repeat(31));
        assert_eq!(long.len(), 63);
        let derived = derived_name(&long);
        assert!(derived.len() <= 28, "{derived}");

        let mut samples: Vec<String> = [
            "pg",
            "9lives",
            "a--b",
            "",
            "-",
            "x",
            "postgres",
            "pg-",
            "PG",
            "ciphera",
            "Mon Projet",
            "--a--",
            "0",
            "a-",
            "projet_é",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        samples.push(long);
        samples.push("z".repeat(63));
        samples.push(format!("{}-x", "y".repeat(26)));
        samples.push("1".repeat(63));
        for project in &samples {
            let derived = derived_name(project);
            assert!(valid_name(&derived), "{project:?} -> {derived:?}");
            assert!(derived.len() <= 28, "{project:?} -> {derived:?}");
        }
    }

    #[test]
    fn mongodb_has_no_fixed_connection_limit() {
        assert_eq!(Engine::Mongodb.max_connections(), None);
        assert_eq!(Engine::Postgresql.max_connections(), Some(100));
        assert_eq!(Engine::Mysql.max_connections(), Some(151));
        assert_eq!(Engine::Mariadb.max_connections(), Some(151));
        assert_eq!(Engine::Redis.max_connections(), Some(10000));
    }

    #[test]
    fn app_account_replaces_dashes() {
        assert_eq!(account_name("prod-main", Account::App), "prod_main");
        assert_eq!(account_name("a-b-c", Account::App), "a_b_c");
        assert_eq!(account_name("prod-main", Account::Admin), "ciphera_admin");
        assert_eq!(
            account_name("prod-main", Account::Replication),
            "ciphera_replication"
        );
        assert_eq!(host("prod-main"), "prod-main.db.internal");
        assert_eq!(replica_host("prod-main", 2), "prod-main-r2.db.internal");
    }

    #[test]
    fn url_forms_per_engine() {
        let p = SIMPLE_PASSWORD.as_str();
        let h = host("prod-main");
        assert_eq!(
            connection_url(Engine::Postgresql, "prod-main", p, &h).as_str(),
            "postgres://prod_main:Abc123@prod-main.db.internal:5432/prod_main"
        );
        assert_eq!(
            connection_url(Engine::Mysql, "prod-main", p, &h).as_str(),
            "mysql://prod_main:Abc123@prod-main.db.internal:3306/prod_main"
        );
        assert_eq!(
            connection_url(Engine::Mariadb, "prod-main", p, &h).as_str(),
            "mysql://prod_main:Abc123@prod-main.db.internal:3306/prod_main"
        );
        assert_eq!(
            connection_url(Engine::Mongodb, "prod-main", p, &h).as_str(),
            "mongodb://prod_main:Abc123@prod-main.db.internal:27017/prod_main?authSource=prod_main"
        );
        assert_eq!(
            connection_url(Engine::Redis, "prod-main", p, &h).as_str(),
            "redis://prod_main:Abc123@prod-main.db.internal:6379/0"
        );
        let r = replica_host("prod-main", 1);
        assert_eq!(
            connection_url(Engine::Postgresql, "prod-main", p, &r).as_str(),
            "postgres://prod_main:Abc123@prod-main-r1.db.internal:5432/prod_main"
        );
    }

    #[test]
    fn url_encodes_user_and_password() {
        let url = connection_url(
            Engine::Postgresql,
            "ab",
            &RESERVED_CHARS_PASSWORD,
            "ab.db.internal",
        );
        assert_eq!(
            url.as_str(),
            "postgres://ab:p%40ss%2Fword%3A@ab.db.internal:5432/ab"
        );
        let url = connection_url(
            Engine::Redis,
            "ab",
            &SPECIAL_CHARS_PASSWORD,
            "ab.db.internal",
        );
        assert_eq!(
            url.as_str(),
            "redis://ab:a%20b%25%3F%23%26%3D%2B@ab.db.internal:6379/0"
        );
    }

    #[test]
    fn passwords_are_alphanumeric_32_to_64() {
        assert!(valid_password(&"a".repeat(32)));
        assert!(valid_password(&"Z9".repeat(32)));
        assert!(!valid_password(&"a".repeat(31)));
        assert!(!valid_password(&"a".repeat(65)));
        assert!(!valid_password(&format!("{}-", "a".repeat(32))));
        assert!(!valid_password(&format!("{}é", "a".repeat(32))));
    }

    #[test]
    fn image_outside_catalog_is_refused() {
        let pinned = image_for(Engine::Postgresql, "17").unwrap();
        let (tagged, _) = pinned.split_once('@').unwrap();
        for refused in [
            "postgres:17",
            "docker.io/library/postgres:17",
            tagged,
            &format!("{tagged}@sha256:{}", "0".repeat(64)),
            &pinned.to_uppercase(),
            &format!("{pinned} "),
            &format!(" {pinned}"),
            &format!("{pinned}\n"),
            pinned.strip_prefix("docker.io/library/").unwrap(),
            "",
        ] {
            assert!(!in_catalog(refused), "{refused:?} accepte");
        }
        assert!(in_catalog(pinned));
        assert_eq!(image_for(Engine::Postgresql, "15"), None);
        assert_eq!(image_for(Engine::Redis, "7"), None);
        assert_eq!(image_for(Engine::Mysql, ""), None);
        assert_eq!(image_for(Engine::Mysql, "8.4.13"), None);
    }
}
