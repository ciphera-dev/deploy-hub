//! Bases qu'un depot attend sans les declarer comme service Compose (tache
//! 14) : moteur par moteur, d'apres les noms de variables, le schema d'URL
//! lu dans un defaut du fichier ou dans `.env.example`, et les images des
//! services du fichier.
//!
//! # Regles
//! - Famille par prefixe : `POSTGRES_*`, `POSTGRESQL_*` et `PGHOST`…
//!   (PostgreSQL) ; `MYSQL_*` ; `MARIADB_*` ; `MONGO_*`, `MONGODB_*` ;
//!   `REDIS_*`.
//! - `DATABASE_URL`, `DB_*`, `*_DATABASE_URL` : famille generique, dont le
//!   moteur vient du schema lu (`postgres`, `mysql`, `mongodb+srv`…). Sans
//!   schema : PostgreSQL, moteur incertain. Un schema d'un autre moteur
//!   (`sqlite`, `file:`…) : aucune base (Ciphera ne la fournit pas).
//! - Aucune base pour un moteur qui a deja un service dans le fichier
//!   (MySQL et MariaDB se valent), aucune base generique si le fichier a un
//!   service de base.
//!
//! # Contenu hostile
//! Une valeur lue (defaut, `.env.example`, `ENV` d'un Dockerfile) ne sert
//! qu'a en tirer le schema, ramene a un mot d'une liste fixe
//! ([`scheme_of`]) : elle n'est jamais gardee, renvoyee ni journalisee.
//! Lecture lineaire, bornee par la taille des fichiers (lue par l'appelant)
//! et par [`MAX_NAMES`].

use std::collections::BTreeMap;

use api_types::github::ExpectedDatabaseView;
use shared::databases::Engine;

use crate::domain::secret_gen;

/// Noms de variables lus au plus dans un fichier.
pub const MAX_NAMES: usize = 200;
/// Variables liees au plus par base attendue.
pub const MAX_RELATED: usize = 32;
/// Octets au plus examines en tete d'une valeur pour trouver son schema.
const MAX_SCHEME_PREFIX: usize = 32;

/// Base qu'un depot attend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedDatabase {
    pub engine: Engine,
    /// `false` : moteur devine (famille generique sans schema).
    pub engine_certain: bool,
    /// Variable qui recevra l'URL de connexion.
    pub variable: String,
    /// Autres variables de la famille (`POSTGRES_USER`, `DB_HOST`…).
    pub related: Vec<String>,
}

impl ExpectedDatabase {
    pub fn view(&self) -> ExpectedDatabaseView {
        ExpectedDatabaseView {
            engine: self.engine.as_str().to_string(),
            engine_certain: self.engine_certain,
            variable: self.variable.clone(),
            related: self.related.clone(),
        }
    }
}

/// Moteur d'une image de service (nom exact du dernier segment, sans
/// registre, etiquette ni digest) : `postgres`, `postgis`, `timescaledb`…
/// pour PostgreSQL ; `redis`, `valkey`, `keydb`, `dragonfly` pour Redis.
/// Les outils autour d'un moteur (`mongo-express`, `redis-commander`,
/// `postgres-exporter`) n'en sont pas.
pub fn engine_of_image(image: &str) -> Option<Engine> {
    let raw = image.trim().split('@').next().unwrap_or("");
    let last = raw.rsplit('/').next().unwrap_or(raw);
    let last = last.split(':').next().unwrap_or(last).to_ascii_lowercase();
    Some(match last.as_str() {
        "postgres"
        | "postgresql"
        | "postgis"
        | "timescaledb"
        | "timescaledb-ha"
        | "timescaledb-postgis"
        | "pgvector" => Engine::Postgresql,
        "mysql" | "mysql-server" => Engine::Mysql,
        "mariadb" => Engine::Mariadb,
        "mongo" | "mongodb" | "mongodb-community-server" | "mongodb-enterprise-server" => {
            Engine::Mongodb
        }
        "redis" | "redis-stack" | "redis-stack-server" | "valkey" | "keydb" | "dragonfly" => {
            Engine::Redis
        }
        _ => return None,
    })
}

/// Moteur d'une image d'un service de role base de donnees : nom exact
/// ([`engine_of_image`]), sinon prefixe du dernier segment
/// (`bitnami/postgresql-repmgr`, `postgres-custom`, `mysql-cluster`…).
pub fn engine_of_database_image(image: &str) -> Option<Engine> {
    if let Some(e) = engine_of_image(image) {
        return Some(e);
    }
    let raw = image.trim().split('@').next().unwrap_or("");
    let last = raw.rsplit('/').next().unwrap_or(raw);
    let last = last.split(':').next().unwrap_or(last).to_ascii_lowercase();
    [
        ("postgres", Engine::Postgresql),
        ("postgis", Engine::Postgresql),
        ("timescaledb", Engine::Postgresql),
        ("pgvector", Engine::Postgresql),
        ("mariadb", Engine::Mariadb),
        ("mysql", Engine::Mysql),
        ("mongo", Engine::Mongodb),
    ]
    .iter()
    .find(|(p, _)| last.starts_with(p))
    .map(|(_, e)| *e)
}

/// Moteur d'un schema lu (`postgres`, `postgresql`, `mysql`, `mariadb`,
/// `mongodb`, `mongodb+srv`, `redis`, `rediss`) ; `None` pour tout autre.
pub fn engine_of_scheme(scheme: &str) -> Option<Engine> {
    match scheme {
        "postgres" | "postgresql" | "pgsql" | "postgis" => Some(Engine::Postgresql),
        "mysql" | "mysql2" => Some(Engine::Mysql),
        "mariadb" => Some(Engine::Mariadb),
        "mongodb" | "mongodb+srv" => Some(Engine::Mongodb),
        "redis" | "rediss" => Some(Engine::Redis),
        _ => None,
    }
}

/// Schema de la valeur `value` de `name`, ramene a un mot d'une liste fixe
/// (`postgres`, `mysql`, `mariadb`, `mongodb`, `redis`, ou `other` pour un
/// schema d'un autre moteur) : rien du texte n'est recopie.
///
/// - URL : `postgresql://…`, `postgresql+asyncpg://…`, `jdbc:mysql://…`,
///   `mongodb+srv://…`, `rediss://…`, `sqlite:///…`, `file:./dev.db`.
/// - Pilote nomme d'une famille de base (`DB_CONNECTION=mysql`,
///   `DB_DRIVER=pgsql`, Laravel et semblables) : mot nu.
///
/// `None` : aucun schema reconnaissable (variable, valeur vide…).
pub fn scheme_of(name: &str, value: &str) -> Option<&'static str> {
    let v = value.trim().trim_matches(['"', '\'']).trim();
    if v.is_empty() || v.starts_with('$') {
        return None;
    }
    let head = &v.as_bytes()[..v.len().min(MAX_SCHEME_PREFIX)];
    let lowered: Vec<u8> = head.iter().map(u8::to_ascii_lowercase).collect();
    let lower: &[u8] = lowered.strip_prefix(b"jdbc:").unwrap_or(&lowered);
    if lower.starts_with(b"file:") {
        return Some("other");
    }
    if let Some(end) = lower.windows(3).position(|w| w == b"://") {
        let scheme = &lower[..end];
        if scheme.is_empty()
            || !scheme[0].is_ascii_alphabetic()
            || !scheme
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(*c, b'+' | b'-' | b'.'))
        {
            return None;
        }
        // `mongodb+srv` garde son suffixe ; `postgresql+asyncpg` (pilote
        // SQLAlchemy) est un `postgresql`.
        let base = if scheme == b"mongodb+srv" {
            scheme
        } else {
            scheme.split(|c| *c == b'+').next().unwrap_or(scheme)
        };
        return Some(canonical(base));
    }
    let upper = name.to_ascii_uppercase();
    let driver = ["_CONNECTION", "_DRIVER", "_ENGINE", "_DIALECT", "_TYPE"]
        .iter()
        .any(|s| upper.ends_with(s));
    if driver && secret_gen::database_family(&upper) {
        return match lower {
            b"pgsql" | b"postgres" | b"postgresql" | b"mysql" | b"mariadb" | b"mongodb"
            | b"redis" => Some(canonical(lower)),
            b"sqlite" | b"sqlite3" | b"sqlsrv" | b"mssql" | b"oracle" => Some("other"),
            _ => None,
        };
    }
    None
}

fn canonical(scheme: &[u8]) -> &'static str {
    match scheme {
        b"postgres" | b"postgresql" | b"pgsql" | b"postgis" => "postgres",
        b"mysql" | b"mysql2" => "mysql",
        b"mariadb" => "mariadb",
        b"mongodb" | b"mongodb+srv" => "mongodb",
        b"redis" | b"rediss" => "redis",
        _ => "other",
    }
}

/// Nom de variable (`[A-Za-z_][A-Za-z0-9_]{0,127}`).
fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=128).contains(&b.len())
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// Schemas de `.env.example` (ou `.env.sample`, `.env.template`) : pour
/// chaque `CLE=valeur`, le mot de [`scheme_of`] ; la valeur est oubliee a
/// la lecture.
pub fn env_template_schemes(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (key, value) in super::env_hints::template_entries(text) {
        if out.len() == MAX_NAMES {
            break;
        }
        if valid_name(key)
            && let Some(s) = scheme_of(key, value)
        {
            out.entry(key.to_string()).or_insert_with(|| s.to_string());
        }
    }
    out
}

/// Ce qu'un Dockerfile dit de ses variables : noms des `ENV` et `ARG`
/// (ordre du fichier, [`MAX_NAMES`] au plus) et schema de leur valeur.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DockerfileEnv {
    pub names: Vec<String>,
    pub schemes: BTreeMap<String, String>,
    /// Plus de [`MAX_NAMES`] noms : liste partielle.
    pub truncated: bool,
}

/// Mots d'une instruction, separes par des blancs hors guillemets (les
/// guillemets restent dans le mot). Lineaire.
fn shell_words(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c.is_whitespace() => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
            }
            None => {
                if start.is_none() {
                    start = Some(i);
                }
                if c == '"' || c == '\'' {
                    quote = Some(c);
                }
            }
        }
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

/// Lit les lignes `ENV` et `ARG` d'un Dockerfile (contenu non fiable) :
/// `ENV CLE=valeur CLE2="v"`, forme ancienne `ENV CLE valeur`, `ARG NOM`,
/// `ARG NOM=defaut`. Lignes continuees par `\`.
pub fn dockerfile_env(text: &str) -> DockerfileEnv {
    fn add(out: &mut DockerfileEnv, name: &str, value: Option<&str>) {
        if !valid_name(name) {
            return;
        }
        if !out.names.iter().any(|n| n == name) {
            if out.names.len() == MAX_NAMES {
                out.truncated = true;
                return;
            }
            out.names.push(name.to_string());
        }
        if let Some(s) = value.and_then(|v| scheme_of(name, v)) {
            out.schemes
                .entry(name.to_string())
                .or_insert_with(|| s.to_string());
        }
    }
    let mut out = DockerfileEnv::default();
    let mut logical = String::new();
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        // Commentaire, meme au milieu d'une instruction continuee (Docker
        // l'ignore aussi).
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(head) = trimmed.strip_suffix('\\') {
            logical.push_str(head);
            logical.push(' ');
            continue;
        }
        logical.push_str(trimmed);
        lines.push(std::mem::take(&mut logical));
    }
    if !logical.is_empty() {
        lines.push(logical);
    }
    for line in &lines {
        let line = line.trim_start();
        let (instruction, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let env = instruction.eq_ignore_ascii_case("ENV");
        if !env && !instruction.eq_ignore_ascii_case("ARG") {
            continue;
        }
        let words = shell_words(rest);
        let legacy = env && words.first().is_some_and(|w| !w.contains('='));
        if legacy {
            // `ENV CLE valeur avec espaces`.
            let key = words[0];
            let value = rest.trim_start()[key.len()..].trim();
            add(&mut out, key, Some(value));
            continue;
        }
        for w in words {
            match w.split_once('=') {
                Some((k, v)) => add(&mut out, k, Some(v)),
                None => add(&mut out, w, None),
            }
        }
    }
    out
}

/// Famille d'une variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Engine(Engine),
    Generic,
}

fn family(name: &str) -> Option<Family> {
    let upper = name.to_ascii_uppercase();
    let starts = |ps: &[&str]| ps.iter().any(|p| upper.starts_with(p));
    Some(if starts(&["POSTGRES_", "POSTGRESQL_"]) {
        Family::Engine(Engine::Postgresql)
    } else if starts(&["MYSQL_"]) {
        Family::Engine(Engine::Mysql)
    } else if starts(&["MARIADB_"]) {
        Family::Engine(Engine::Mariadb)
    } else if starts(&["MONGO_", "MONGODB_"]) {
        Family::Engine(Engine::Mongodb)
    } else if starts(&["REDIS_"]) {
        Family::Engine(Engine::Redis)
    } else if upper.starts_with("PG") && secret_gen::database_family(&upper) {
        // `PGHOST`, `PGUSER`… (liste de `secret_gen::database_family`).
        Family::Engine(Engine::Postgresql)
    } else if secret_gen::database_family(&upper) {
        Family::Generic
    } else {
        return None;
    })
}

/// Nom de la variable d'un moteur quand le nom par defaut est deja pris
/// par une autre base attendue.
fn engine_variable(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgresql => "POSTGRES_URL",
        Engine::Mysql => "MYSQL_URL",
        Engine::Mariadb => "MARIADB_URL",
        Engine::Mongodb => "MONGODB_URL",
        Engine::Redis => "REDIS_URL",
    }
}

/// MySQL et MariaDB se valent (meme protocole, memes variables
/// `MYSQL_*`) : un service de l'un couvre l'autre.
fn covers(service: Engine, wanted: Engine) -> bool {
    let mysqlish = |e| matches!(e, Engine::Mysql | Engine::Mariadb);
    service == wanted || (mysqlish(service) && mysqlish(wanted))
}

/// Variable qui recevra l'URL : le nom par defaut du moteur s'il est lu
/// (`DATABASE_URL`, `REDIS_URL`), sinon la premiere adresse en `_URL`, sinon
/// la premiere adresse (`_URI`, `_DSN`), sinon le nom par defaut.
fn chosen<'a>(engine: Engine, members: &[&'a str]) -> Option<&'a str> {
    let default = engine.default_variable();
    let address = |n: &&&str| secret_gen::data_address(n);
    members
        .iter()
        .find(|n| **n == default)
        .or_else(|| {
            members
                .iter()
                .filter(address)
                .find(|n| n.to_ascii_uppercase().ends_with("_URL"))
        })
        .or_else(|| members.iter().find(address))
        .copied()
}

struct Group {
    engine: Engine,
    certain: bool,
    /// Indices dans `variables` (ordre d'origine).
    members: Vec<usize>,
}

/// Bases attendues d'apres les variables lues (`variables`, dans l'ordre de
/// l'analyse), les moteurs des services du fichier Compose (`services`,
/// vide hors Compose), la presence d'un service de base de moteur inconnu
/// (`generic_service`) et le schema d'URL lu pour chaque variable
/// (`schemes`, mots de [`scheme_of`] ou noms bruts). Au plus une base par
/// moteur, dans l'ordre d'apparition.
pub fn expected(
    variables: &[&str],
    services: &[Engine],
    generic_service: bool,
    schemes: &BTreeMap<String, String>,
) -> Vec<ExpectedDatabase> {
    let mut groups: Vec<Group> = Vec::new();
    let mut generic: Vec<usize> = Vec::new();
    for (i, name) in variables.iter().enumerate() {
        if variables[..i].contains(name) {
            continue;
        }
        match family(name) {
            // `MYSQL_*` et `MARIADB_*` : une seule base, MariaDB des qu'une
            // variable la nomme (l'image mariadb lit aussi `MYSQL_*`).
            Some(Family::Engine(engine)) => {
                match groups.iter().position(|g| covers(g.engine, engine)) {
                    Some(g) => {
                        groups[g].members.push(i);
                        if engine == Engine::Mariadb {
                            groups[g].engine = Engine::Mariadb;
                        }
                    }
                    None => groups.push(Group {
                        engine,
                        certain: true,
                        members: vec![i],
                    }),
                }
            }
            Some(Family::Generic) => generic.push(i),
            None => {}
        }
    }

    // Famille generique : aucune base si le fichier a un service de base
    // (tout moteur sauf Redis, ou un moteur inconnu).
    let database_service = generic_service || services.iter().any(|e| *e != Engine::Redis);
    if !generic.is_empty() && !database_service {
        let names: Vec<&str> = generic.iter().map(|i| variables[*i]).collect();
        // Schema de la variable retenue d'abord, puis des autres.
        let first = chosen(Engine::Postgresql, &names);
        let scheme = first
            .into_iter()
            .chain(names.iter().copied())
            .find_map(|n| schemes.get(n));
        let resolved = match scheme {
            Some(s) => engine_of_scheme(s).map(|e| (e, true)),
            None => Some((Engine::Postgresql, false)),
        };
        if let Some((engine, certain)) = resolved {
            let others: Vec<usize> = (0..groups.len())
                .filter(|g| groups[*g].engine != Engine::Redis)
                .collect();
            let target = if certain {
                groups.iter().position(|g| covers(g.engine, engine))
            } else if others.len() == 1 {
                // Une seule autre famille de base : la generique en est.
                Some(others[0])
            } else {
                groups.iter().position(|g| g.engine == Engine::Postgresql)
            };
            match target {
                Some(t) => {
                    groups[t].members.extend(generic.iter().copied());
                    groups[t].members.sort_unstable();
                }
                None => groups.push(Group {
                    engine,
                    certain,
                    members: generic.clone(),
                }),
            }
        }
    }

    groups.retain(|g| !services.iter().any(|s| covers(*s, g.engine)));
    // Service de base de moteur inconnu (image variable sans defaut, moteur
    // non reconnu) : il sert peut-etre n'importe quelle famille de base ;
    // seul Redis (cache) reste attendu.
    if generic_service {
        groups.retain(|g| g.engine == Engine::Redis);
    }
    groups.sort_by_key(|g| g.members.first().copied());

    // Variables uniques : d'abord celles lues par chaque base, puis le nom
    // par defaut (`DATABASE_URL`) au premier qui n'en a pas, puis un nom par
    // moteur (`MONGODB_URL`, `MYSQL_URL`…).
    let names: Vec<Vec<&str>> = groups
        .iter()
        .map(|g| g.members.iter().map(|i| variables[*i]).collect())
        .collect();
    let mut taken: Vec<Option<String>> = groups
        .iter()
        .zip(&names)
        .map(|(g, n)| chosen(g.engine, n).map(str::to_string))
        .collect();
    for i in 0..groups.len() {
        if taken[i].is_some() {
            continue;
        }
        let engine = groups[i].engine;
        let used = |name: &str, taken: &[Option<String>]| {
            taken.iter().any(|t| t.as_deref() == Some(name))
                || names.iter().flatten().any(|n| *n == name)
        };
        let mut pick = engine.default_variable().to_string();
        if used(&pick, &taken) {
            pick = engine_variable(engine).to_string();
        }
        let base = pick.clone();
        let mut n = 2;
        while used(&pick, &taken) {
            pick = format!("{base}_{n}");
            n += 1;
        }
        taken[i] = Some(pick);
    }

    groups
        .into_iter()
        .zip(names)
        .zip(taken)
        .map(|((g, names), variable)| {
            let variable = variable.unwrap_or_else(|| g.engine.default_variable().to_string());
            let related: Vec<String> = names
                .iter()
                .filter(|n| **n != variable)
                .take(MAX_RELATED)
                .map(|n| (*n).to_string())
                .collect();
            ExpectedDatabase {
                engine: g.engine,
                engine_certain: g.certain,
                variable,
                related,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn schemes(list: &[(&str, &str)]) -> BTreeMap<String, String> {
        list.iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn postgres_vars_without_service_expect_postgresql() {
        let got = expected(
            &[
                "NODE_ENV",
                "POSTGRES_USER",
                "POSTGRES_PASSWORD",
                "POSTGRES_DB",
            ],
            &[],
            false,
            &none(),
        );
        assert_eq!(
            got,
            vec![ExpectedDatabase {
                engine: Engine::Postgresql,
                engine_certain: true,
                variable: "DATABASE_URL".into(),
                related: vec![
                    "POSTGRES_USER".into(),
                    "POSTGRES_PASSWORD".into(),
                    "POSTGRES_DB".into()
                ],
            }]
        );
        // `PGHOST`… sont de la meme famille.
        let got = expected(&["PGHOST", "PGPASSWORD"], &[], false, &none());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].engine, Engine::Postgresql);
        assert!(got[0].engine_certain);
    }

    #[test]
    fn compose_postgres_service_expects_nothing() {
        let got = expected(
            &["DATABASE_URL", "POSTGRES_PASSWORD"],
            &[Engine::Postgresql],
            false,
            &none(),
        );
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn postgres_service_but_redis_url_expects_redis_only() {
        let got = expected(
            &["DATABASE_URL", "POSTGRES_PASSWORD", "REDIS_URL"],
            &[Engine::Postgresql],
            false,
            &none(),
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].engine, Engine::Redis);
        assert_eq!(got[0].variable, "REDIS_URL");
        assert!(got[0].related.is_empty());
    }

    #[test]
    fn generic_url_with_mysql_scheme_expects_mysql() {
        let got = expected(
            &["DATABASE_URL", "DB_POOL"],
            &[],
            false,
            &schemes(&[("DATABASE_URL", "mysql")]),
        );
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].engine, Engine::Mysql);
        assert!(got[0].engine_certain);
        assert_eq!(got[0].variable, "DATABASE_URL");
        assert_eq!(got[0].related, vec!["DB_POOL".to_string()]);
        // Schema brut (`mongodb+srv`) accepte aussi.
        let got = expected(
            &["DATABASE_URL"],
            &[],
            false,
            &schemes(&[("DATABASE_URL", "mongodb+srv")]),
        );
        assert_eq!(got[0].engine, Engine::Mongodb);
        // Pilote nomme (Laravel) : schema d'une autre variable de la famille.
        let got = expected(
            &["DB_HOST", "DB_CONNECTION"],
            &[],
            false,
            &schemes(&[("DB_CONNECTION", "mysql")]),
        );
        assert_eq!(got[0].engine, Engine::Mysql);
        assert_eq!(got[0].variable, "DATABASE_URL");
        assert_eq!(got[0].related, vec!["DB_HOST", "DB_CONNECTION"]);
    }

    #[test]
    fn generic_url_without_scheme_is_uncertain_postgresql() {
        let got = expected(&["DATABASE_URL"], &[], false, &none());
        assert_eq!(
            got,
            vec![ExpectedDatabase {
                engine: Engine::Postgresql,
                engine_certain: false,
                variable: "DATABASE_URL".into(),
                related: vec![],
            }]
        );
        // Un schema d'un moteur que Ciphera ne fournit pas : aucune base.
        let got = expected(
            &["DATABASE_URL"],
            &[],
            false,
            &schemes(&[("DATABASE_URL", "other")]),
        );
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn generic_url_with_any_database_service_expects_nothing() {
        for services in [
            &[Engine::Mysql][..],
            &[Engine::Mongodb][..],
            &[Engine::Mariadb][..],
        ] {
            let got = expected(
                &["DATABASE_URL"],
                services,
                false,
                &schemes(&[("DATABASE_URL", "postgres")]),
            );
            assert!(got.is_empty(), "{services:?} : {got:?}");
        }
        // Service de base de moteur inconnu (CockroachDB, image variable…).
        assert!(expected(&["DATABASE_URL"], &[], true, &none()).is_empty());
        // Un service Redis n'est pas une base : DATABASE_URL reste attendue.
        let got = expected(&["DATABASE_URL"], &[Engine::Redis], false, &none());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].engine, Engine::Postgresql);
        // MySQL et MariaDB se valent : l'image mariadb lit `MYSQL_*`.
        assert!(expected(&["MYSQL_PASSWORD"], &[Engine::Mariadb], false, &none()).is_empty());
    }

    #[test]
    fn valkey_service_counts_as_redis() {
        for image in [
            "valkey/valkey",
            "valkey",
            "bitnami/redis",
            "eqalpha/keydb",
            "dragonflydb/dragonfly",
        ] {
            assert_eq!(engine_of_image(image), Some(Engine::Redis), "{image}");
        }
        let services: Vec<Engine> = engine_of_image("valkey/valkey").into_iter().collect();
        assert!(expected(&["REDIS_URL", "REDIS_HOST"], &services, false, &none()).is_empty());
        for (image, engine) in [
            ("postgres", Engine::Postgresql),
            ("postgis/postgis", Engine::Postgresql),
            ("timescale/timescaledb", Engine::Postgresql),
            ("bitnami/postgresql", Engine::Postgresql),
            ("mysql", Engine::Mysql),
            ("mariadb", Engine::Mariadb),
            ("mongo", Engine::Mongodb),
        ] {
            assert_eq!(engine_of_image(image), Some(engine), "{image}");
        }
        for tool in [
            "mongo-express",
            "rediscommander/redis-commander",
            "prometheuscommunity/postgres-exporter",
            "memcached",
            "",
        ] {
            assert_eq!(engine_of_image(tool), None, "{tool}");
        }
    }

    #[test]
    fn url_variable_is_preferred_and_others_are_related() {
        let got = expected(
            &[
                "POSTGRES_HOST",
                "POSTGRES_USER",
                "POSTGRES_URL",
                "POSTGRES_DSN",
            ],
            &[],
            false,
            &none(),
        );
        assert_eq!(got[0].variable, "POSTGRES_URL");
        assert_eq!(
            got[0].related,
            vec!["POSTGRES_HOST", "POSTGRES_USER", "POSTGRES_DSN"]
        );
        // Le nom par defaut du moteur passe avant une autre adresse, et la
        // famille generique rejoint la seule famille de base du depot.
        let got = expected(
            &["SHADOW_DATABASE_URL", "POSTGRES_PASSWORD", "DATABASE_URL"],
            &[],
            false,
            &none(),
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].engine_certain);
        assert_eq!(got[0].variable, "DATABASE_URL");
        assert_eq!(
            got[0].related,
            vec!["SHADOW_DATABASE_URL", "POSTGRES_PASSWORD"]
        );
    }

    #[test]
    fn mongodb_uri_is_the_variable() {
        let got = expected(&["MONGODB_DB", "MONGODB_URI"], &[], false, &none());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].engine, Engine::Mongodb);
        assert_eq!(got[0].variable, "MONGODB_URI");
        assert_eq!(got[0].related, vec!["MONGODB_DB"]);
    }

    #[test]
    fn several_engines_keep_the_order_of_the_variables() {
        let got = expected(
            &["REDIS_HOST", "MYSQL_USER", "MONGO_URL", "REDIS_PORT"],
            &[],
            false,
            &none(),
        );
        let engines: Vec<Engine> = got.iter().map(|d| d.engine).collect();
        assert_eq!(engines, [Engine::Redis, Engine::Mysql, Engine::Mongodb]);
        assert_eq!(got[0].variable, "REDIS_URL");
        assert_eq!(got[0].related, vec!["REDIS_HOST", "REDIS_PORT"]);
        assert!(expected(&["NODE_ENV", "PORT"], &[], false, &none()).is_empty());
    }

    /// Relecture I1 : un service de base de moteur inconnu couvre toutes
    /// les familles de base, Redis excepte.
    #[test]
    fn unknown_database_service_leaves_only_redis() {
        let got = expected(
            &[
                "POSTGRES_PASSWORD",
                "MYSQL_USER",
                "DATABASE_URL",
                "REDIS_URL",
            ],
            &[],
            true,
            &none(),
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].engine, Engine::Redis);
        for (image, engine) in [
            ("bitnami/postgresql-repmgr", Engine::Postgresql),
            ("acme/postgres-custom", Engine::Postgresql),
            ("mysql-cluster", Engine::Mysql),
            ("mariadb-galera", Engine::Mariadb),
            ("postgres", Engine::Postgresql),
        ] {
            assert_eq!(engine_of_database_image(image), Some(engine), "{image}");
        }
        assert_eq!(engine_of_database_image("cockroachdb/cockroach"), None);
        // Le prefixe ne vaut que pour un service de role base.
        assert_eq!(engine_of_image("bitnami/postgresql-repmgr"), None);
    }

    /// Relecture I2 : deux bases ne recoivent jamais la meme variable.
    #[test]
    fn expected_variables_are_unique() {
        for (vars, list) in [
            (
                &["DATABASE_URL", "MONGO_INITDB_DATABASE"][..],
                schemes(&[("DATABASE_URL", "postgres")]),
            ),
            (
                &["MONGO_INITDB_DATABASE", "DATABASE_URL"][..],
                schemes(&[("DATABASE_URL", "postgres")]),
            ),
            (&["POSTGRES_USER", "MYSQL_USER"][..], none()),
            (
                &["MONGO_HOST", "POSTGRES_USER", "MYSQL_USER", "REDIS_HOST"][..],
                none(),
            ),
        ] {
            let got = expected(vars, &[], false, &list);
            assert!(got.len() >= 2, "{vars:?} : {got:?}");
            let mut seen: Vec<&str> = got.iter().map(|d| d.variable.as_str()).collect();
            seen.sort_unstable();
            seen.dedup();
            assert_eq!(seen.len(), got.len(), "{vars:?} : {got:?}");
        }
        // La base qui lit DATABASE_URL la garde ; l'autre prend un nom par
        // moteur.
        let got = expected(
            &["MONGO_INITDB_DATABASE", "DATABASE_URL"],
            &[],
            false,
            &schemes(&[("DATABASE_URL", "postgres")]),
        );
        let by: Vec<(Engine, &str)> = got
            .iter()
            .map(|d| (d.engine, d.variable.as_str()))
            .collect();
        assert_eq!(
            by,
            [
                (Engine::Mongodb, "MONGODB_URL"),
                (Engine::Postgresql, "DATABASE_URL")
            ]
        );
        // Sans variable lue : le premier garde le nom par defaut.
        let got = expected(&["POSTGRES_USER", "MYSQL_USER"], &[], false, &none());
        let by: Vec<(Engine, &str)> = got
            .iter()
            .map(|d| (d.engine, d.variable.as_str()))
            .collect();
        assert_eq!(
            by,
            [
                (Engine::Postgresql, "DATABASE_URL"),
                (Engine::Mysql, "MYSQL_URL")
            ]
        );
    }

    /// Relecture M4 : MySQL et MariaDB ne font qu'une base.
    #[test]
    fn mysql_and_mariadb_make_one_database() {
        let got = expected(
            &["MYSQL_USER", "MARIADB_ROOT_PASSWORD"],
            &[],
            false,
            &none(),
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].engine, Engine::Mariadb);
        let got = expected(
            &["MYSQL_USER", "DATABASE_URL", "REDIS_HOST"],
            &[],
            false,
            &schemes(&[("DATABASE_URL", "mariadb")]),
        );
        let engines: Vec<Engine> = got.iter().map(|d| d.engine).collect();
        assert_eq!(engines, [Engine::Mysql, Engine::Redis], "{got:?}");
        assert_eq!(got[0].variable, "DATABASE_URL");
    }

    #[test]
    fn schemes_are_reduced_to_a_fixed_word() {
        for (value, want) in [
            ("postgresql://u:p@h/db", Some("postgres")),
            ("\"postgres://u:p@h/db\"", Some("postgres")),
            ("postgresql+asyncpg://u:p@h/db", Some("postgres")),
            ("jdbc:mysql://h/db", Some("mysql")),
            ("mongodb+srv://u:p@cluster/db", Some("mongodb")),
            ("rediss://h:6380", Some("redis")),
            ("mariadb://h/db", Some("mariadb")),
            ("mysql2://u:p@h/db", Some("mysql")),
            ("postgis://u:p@h/db", Some("postgres")),
            ("sqlite:///data.db", Some("other")),
            ("file:./dev.db", Some("other")),
            ("s3cr3t-value://x", Some("other")),
            ("${DATABASE_URL}", None),
            ("", None),
            ("://x", None),
            ("pa ss://x", None),
        ] {
            assert_eq!(scheme_of("DATABASE_URL", value), want, "{value}");
        }
        assert_eq!(scheme_of("DB_CONNECTION", "mysql"), Some("mysql"));
        assert_eq!(scheme_of("DB_CONNECTION", "pgsql"), Some("postgres"));
        assert_eq!(scheme_of("DB_CONNECTION", "sqlite"), Some("other"));
        assert_eq!(scheme_of("DB_HOST", "mysql"), None);
        assert_eq!(scheme_of("APP_TYPE", "mysql"), None);
    }

    #[test]
    fn env_template_keeps_schemes_only() {
        let text = "# Base\nDATABASE_URL=\"postgresql://user:sentinelle@localhost:5432/app\"\n\
                    export REDIS_URL=redis://:sentinelle@localhost\nDB_CONNECTION=mysql\n\
                    API_KEY=sentinelle\n";
        let got = env_template_schemes(text);
        assert_eq!(
            got,
            schemes(&[
                ("DATABASE_URL", "postgres"),
                ("REDIS_URL", "redis"),
                ("DB_CONNECTION", "mysql"),
            ])
        );
        assert!(!format!("{got:?}").contains("sentinelle"));
    }

    #[test]
    fn dockerfile_env_and_arg_lines() {
        let text = "FROM node:22 AS build\nARG NODE_ENV=production\nARG BUILD_ID\n\
                    ENV DATABASE_URL=\"postgres://u:sentinelle@db/app\" \\\n    REDIS_HOST=cache\n\
                    ENV LEGACY_NAME valeur avec espaces\n# ENV COMMENTED=1\n\
                    ENV INNER=1 \\\n    # commentaire dans la continuation\n    AFTER=2\nenv MONGO_URL mongodb://h/x\n\
                    RUN echo $DATABASE_URL\nENV bad-name=1\n";
        let got = dockerfile_env(text);
        assert_eq!(
            got.names,
            vec![
                "NODE_ENV",
                "BUILD_ID",
                "DATABASE_URL",
                "REDIS_HOST",
                "LEGACY_NAME",
                "INNER",
                "AFTER",
                "MONGO_URL"
            ]
        );
        assert_eq!(
            got.schemes,
            schemes(&[("DATABASE_URL", "postgres"), ("MONGO_URL", "mongodb")])
        );
        assert!(!got.truncated);
        assert!(!format!("{got:?}").contains("sentinelle"));
    }

    #[test]
    fn hostile_inputs_are_bounded_and_do_not_panic() {
        let mut many = String::new();
        for i in 0..(MAX_NAMES + 50) {
            many.push_str(&format!("ENV V{i}=x\n"));
        }
        let got = dockerfile_env(&many);
        assert_eq!(got.names.len(), MAX_NAMES);
        assert!(got.truncated);
        // Guillemet jamais ferme, continuation finale, octets non ASCII.
        for text in [
            "ENV A=\"jamais ferme\nARG B\n",
            "ENV A=1 \\",
            "ENV é=1 ARG\nARG =x\nENV\nARG",
            "ENV DATABASE_URL=é://x\n",
        ] {
            let _ = dockerfile_env(text);
        }
        let long = "p".repeat(100_000);
        assert_eq!(scheme_of("DATABASE_URL", &long), None);
        assert_eq!(scheme_of("DATABASE_URL", &format!("{long}://x")), None);
        assert_eq!(scheme_of("DATABASE_URL", "ééé://x"), None);
        let _ = env_template_schemes(&"A=b\n".repeat(10_000));
    }
}
