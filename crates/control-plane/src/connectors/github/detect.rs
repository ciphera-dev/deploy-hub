//! Detection, dans un depot, des fichiers Compose et du service expose
//! (assistant « Nouveau projet »). Fonctions pures, sans reseau : les routes
//! de `scan` leur passent l'arbre Git et le contenu lus sur GitHub.
//!
//! # Fichiers
//! Nom (insensible a la casse) `compose.y(a)ml`, `docker-compose.y(a)ml`,
//! `(docker-)compose.<variante>.y(a)ml` ou `<variante>.compose.y(a)ml`, la
//! variante en `[A-Za-z0-9_.-]`. Au plus [`MAX_DEPTH`] dossiers, jamais sous
//! un dossier de [`IGNORED_DIRS`], chemin accepte par
//! `shared::validate::path`. Tri : racine d'abord, puis noms canoniques
//! (ordre de recherche de Compose : `compose.yaml`, `compose.yml`,
//! `docker-compose.yaml`, `docker-compose.yml`), puis variantes, puis
//! `*.override.*` ; a rang egal, le moins profond puis l'ordre alphabetique.
//! [`MAX_FILES`] fichiers au plus. Fichier par defaut : le premier qui n'est
//! pas un `override` (un complement, jamais lance seul).
//!
//! # Lecture
//! Contenu non fiable : `serde_norway` (aucune execution, 128 niveaux
//! d'imbrication au plus, sauts d'alias bornes) lu a travers un budget de
//! [`MAX_NODES`] noeuds et [`MAX_SCALAR_BYTES`] octets de texte comptes
//! APRES expansion des alias : une ancre reprise des milliers de fois
//! (amplification lineaire, que la borne de sauts de la crate laisse
//! passer) est refusee des que le budget est epuise, avant d'occuper la
//! memoire. Cles de fusion `<<` appliquees, celles des tables fusionnees
//! d'abord (comme Docker Compose) ; etiquettes
//! (`!reset`, `!!str`…) ignorees ; `${…}` jamais interpole, seul le defaut
//! numerique d'une variable `PORT` est lu.
//!
//! # Service expose (score, du plus probable au moins probable)
//! - port HTTP plausible ([`HTTP_PORTS`]) dans `ports`, `expose` ou `PORT` :
//!   +40 ; seulement 443 : +10 ; autre port : +15 ; aucun port : -30 ;
//!   variable `PORT` : +10. `ports` n'apporte aucun bonus (refuse au
//!   deploiement, voir docs/operations/compose.md) : son port de conteneur
//!   sert d'indice et l'indication rappelle « ports refusés, utilisez
//!   expose » ;
//! - healthcheck HTTP (`http://`, `curl`, `wget`) : +20 ; autre : +3 ;
//! - `build` (code de l'application) : +25 ;
//! - nom usuel : `app`, `web`, `frontend`, `site`… +20 ; `server`, `api`,
//!   `backend` +12 ; `nginx`, `caddy`, `proxy`… +15 ;
//! - proxy (nginx, caddy, traefik…) devant un service construit : +30 ;
//! - image d'infrastructure connue (base de donnees, cache, file, stockage,
//!   recherche, e-mail de test, antivirus, supervision) : -80 ;
//! - tache ponctuelle (`restart: "no"`, migrate, init, seed…) : -60 ;
//!   tache de fond (worker, cron, queue…) : -40 ;
//! - +3 par service dont il depend (+15 au plus), -5 par service qui depend
//!   de lui (-20 au plus) ; `profiles` (service optionnel) : -10.
//!
//! Seuls les noms de services valides (`shared::validate::compose_service`)
//! sont gardes, [`MAX_SERVICES`] au plus : au-dela, le fichier est refuse
//! (`ParseError::TooManyServices`, `compose_too_complex`) plutot que coupe,
//! une liste partielle pouvant cacher le service expose. Image et indication
//! sont bornees ([`MAX_IMAGE_CHARS`], [`MAX_HINT_CHARS`]).
//!
//! Recommande : le meilleur score s'il est positif. Rien d'autre ne sort du
//! fichier que le nom des services, leurs ports, l'image sans registre ni
//! etiquette, `build` et healthcheck oui/non et le role devine : jamais la
//! valeur d'une variable d'environnement.

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;

use serde::de::{self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor};
use serde_json::{Map, Value};

/// Dossiers au plus au-dessus d'un fichier Compose (`a/b/c/d/compose.yml`).
pub const MAX_DEPTH: usize = 4;
/// Fichiers Compose renvoyes au plus.
pub const MAX_FILES: usize = 50;
/// Taille maximale du fichier Compose lu (256 Kio).
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
/// Noeuds YAML au plus, alias developpes.
pub const MAX_NODES: usize = 100_000;
/// Octets de texte (cles et valeurs) au plus, alias developpes.
pub const MAX_SCALAR_BYTES: usize = 4 * 1024 * 1024;
/// Services analyses au plus (noms valides) ; au-dela, fichier refuse.
pub const MAX_SERVICES: usize = 200;
/// Longueur maximale de l'image renvoyee (sinon aucune image).
pub const MAX_IMAGE_CHARS: usize = 128;
/// Longueur maximale d'une indication (coupee par « … »).
pub const MAX_HINT_CHARS: usize = 96;

/// Dossiers jamais parcourus (dependances, sorties de build, outils).
pub const IGNORED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    "vendor",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".cache",
    "target",
    "out",
    "coverage",
    "bower_components",
    ".venv",
    "venv",
    "__pycache__",
    ".terraform",
];

/// Ports HTTP plausibles d'une application.
pub const HTTP_PORTS: &[u16] = &[
    80, 3000, 3001, 4000, 4173, 4200, 5000, 5173, 8000, 8008, 8080, 8081, 8888, 1337,
];

/// Genre d'un fichier Compose trouve.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileKind {
    /// `compose.y(a)ml` ou `docker-compose.y(a)ml`.
    Canonical,
    /// `compose.prod.yml`, `app.compose.yaml`…
    Variant,
    /// `*.override.*` : complement d'un autre fichier.
    Override,
}

/// Fichiers Compose retenus, tries.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub files: Vec<(String, FileKind)>,
    pub default_path: Option<String>,
    /// Plus de [`MAX_FILES`] fichiers : liste coupee.
    pub capped: bool,
}

fn is_variant_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// Variante `x.y` valide : non vide, sans `.` en tete, en fin ni double.
fn valid_variant(v: &str) -> bool {
    !v.is_empty() && v.chars().all(is_variant_char) && v.split('.').all(|s| !s.is_empty())
}

/// Genre du fichier `name` (nom seul, sans dossier), `None` s'il n'est pas
/// un fichier Compose.
pub fn compose_kind(name: &str) -> Option<FileKind> {
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".yaml")
        .or_else(|| lower.strip_suffix(".yml"))?;
    if matches!(stem, "compose" | "docker-compose") {
        return Some(FileKind::Canonical);
    }
    let variant = stem
        .strip_prefix("docker-compose.")
        .or_else(|| stem.strip_prefix("compose."))
        .or_else(|| stem.strip_suffix(".compose"))?;
    if !valid_variant(variant) {
        return None;
    }
    if variant.split('.').any(|s| s == "override") {
        Some(FileKind::Override)
    } else {
        Some(FileKind::Variant)
    }
}

/// Rang d'un nom pour le tri (ordre de recherche de Compose d'abord).
fn rank(name: &str, kind: FileKind) -> u8 {
    match (name.to_ascii_lowercase().as_str(), kind) {
        ("compose.yaml", _) => 0,
        ("compose.yml", _) => 1,
        ("docker-compose.yaml", _) => 2,
        ("docker-compose.yml", _) => 3,
        (_, FileKind::Variant) => 4,
        _ => 5,
    }
}

/// Fichiers Compose parmi les chemins de l'arbre (fichiers seulement).
pub fn select_files<'a>(paths: impl IntoIterator<Item = &'a str>) -> Found {
    let mut hits: Vec<(bool, u8, usize, String, String, FileKind)> = Vec::new();
    for path in paths {
        if shared::validate::path(path).is_err() {
            continue;
        }
        let mut segments: Vec<&str> = path.split('/').collect();
        let Some(name) = segments.pop() else { continue };
        if segments.len() > MAX_DEPTH
            || segments
                .iter()
                .any(|d| IGNORED_DIRS.iter().any(|i| d.eq_ignore_ascii_case(i)))
        {
            continue;
        }
        let Some(kind) = compose_kind(name) else {
            continue;
        };
        hits.push((
            !segments.is_empty(),
            rank(name, kind),
            segments.len(),
            path.to_ascii_lowercase(),
            path.to_string(),
            kind,
        ));
    }
    hits.sort();
    let capped = hits.len() > MAX_FILES;
    hits.truncate(MAX_FILES);
    let default_path = hits
        .iter()
        .find(|h| h.5 != FileKind::Override)
        .map(|h| h.4.clone());
    Found {
        files: hits.into_iter().map(|h| (h.4, h.5)).collect(),
        default_path,
        capped,
    }
}

/// Fichier Compose illisible.
#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    /// YAML invalide, cle de fusion invalide ou document qui n'est pas une
    /// table.
    Invalid,
    /// Budget de noeuds ou d'octets epuise (alias developpes).
    TooComplex,
    /// Plus de [`MAX_SERVICES`] services.
    TooManyServices,
}

/// Message d'erreur du budget, reconnu apres la deserialisation.
const BUDGET_EXCEEDED: &str = "ciphera: budget YAML epuise";

/// Budget partage par tous les noeuds d'un document.
struct Budget {
    nodes: Cell<usize>,
    bytes: Cell<usize>,
}

impl Budget {
    fn charge<E: de::Error>(&self, bytes: usize) -> Result<(), E> {
        let nodes = self.nodes.get() + 1;
        let total = self.bytes.get().saturating_add(bytes);
        if nodes > MAX_NODES || total > MAX_SCALAR_BYTES {
            return Err(E::custom(BUDGET_EXCEEDED));
        }
        self.nodes.set(nodes);
        self.bytes.set(total);
        Ok(())
    }
}

/// Construit un `serde_json::Value` en debitant le budget a chaque noeud.
#[derive(Clone, Copy)]
struct Seed<'a>(&'a Budget);

impl<'de> DeserializeSeed<'de> for Seed<'_> {
    type Value = Value;

    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Seed<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("une valeur YAML")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        self.0.charge(1)?;
        Ok(Value::Bool(v))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        self.0.charge(8)?;
        Ok(Value::from(v))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        self.0.charge(8)?;
        Ok(Value::from(v))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        self.0.charge(8)?;
        Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        self.0.charge(v.len())?;
        Ok(Value::String(v.to_string()))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        self.0.charge(1)?;
        Ok(Value::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        self.visit_unit()
    }

    fn visit_some<D: de::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        self.0.charge(1)?;
        let mut out = Vec::new();
        while let Some(v) = seq.next_element_seed(self)? {
            out.push(v);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        self.0.charge(1)?;
        let mut out = Map::new();
        while let Some(key) = map.next_key_seed(self)? {
            let value = map.next_value_seed(self)?;
            let key = match key {
                Value::String(s) => s,
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Null => "null".to_string(),
                // Cle composee (table ou liste) : sans usage dans Compose.
                _ => continue,
            };
            out.insert(key, value);
        }
        Ok(Value::Object(out))
    }

    /// Valeur etiquetee (`!reset []`, `!override …`) : l'etiquette est
    /// ignoree, la valeur gardee.
    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Value, A::Error> {
        let (_tag, variant): (de::IgnoredAny, _) = data.variant()?;
        variant.newtype_variant_seed(self)
    }
}

/// Applique les cles de fusion `<<` (table ou liste de tables), sans
/// ecraser les cles deja presentes. Les fusions des tables a fusionner sont
/// appliquees d'abord (`x-base: {<<: *common}` puis `app: {<<: *base}`
/// recoit aussi les cles de `common`), comme Docker Compose. Recursion
/// bornee par la profondeur du parseur (128).
fn apply_merge(node: &mut Value) -> Result<(), ParseError> {
    match node {
        Value::Object(map) => {
            let merge = map.remove("<<");
            for child in map.values_mut() {
                apply_merge(child)?;
            }
            let sources = match merge {
                None => return Ok(()),
                Some(Value::Object(m)) => vec![Value::Object(m)],
                Some(Value::Array(list)) => list,
                Some(_) => return Err(ParseError::Invalid),
            };
            for mut source in sources {
                apply_merge(&mut source)?;
                let Value::Object(source) = source else {
                    return Err(ParseError::Invalid);
                };
                for (k, v) in source {
                    map.entry(k).or_insert(v);
                }
            }
            Ok(())
        }
        Value::Array(list) => list.iter_mut().try_for_each(apply_merge),
        _ => Ok(()),
    }
}

/// Lit un fichier Compose (contenu non fiable) en table JSON, cles de
/// fusion appliquees.
pub fn parse(text: &str) -> Result<Value, ParseError> {
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(ParseError::TooComplex);
    }
    let budget = Budget {
        nodes: Cell::new(0),
        bytes: Cell::new(0),
    };
    let deserializer = serde_norway::Deserializer::from_str(text);
    let mut doc = Seed(&budget).deserialize(deserializer).map_err(|e| {
        if e.to_string().contains(BUDGET_EXCEEDED) {
            ParseError::TooComplex
        } else {
            ParseError::Invalid
        }
    })?;
    apply_merge(&mut doc)?;
    if doc.is_object() {
        Ok(doc)
    } else {
        Err(ParseError::Invalid)
    }
}

/// Role devine d'un service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    App,
    Proxy,
    Database,
    Cache,
    Queue,
    Storage,
    Search,
    Mail,
    Antivirus,
    Monitoring,
    Job,
    Worker,
    Other,
}

impl Role {
    /// Infrastructure : jamais le service expose d'une application.
    pub(crate) fn is_infra(self) -> bool {
        matches!(
            self,
            Role::Database
                | Role::Cache
                | Role::Queue
                | Role::Storage
                | Role::Search
                | Role::Mail
                | Role::Antivirus
                | Role::Monitoring
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Role::App => "application",
            Role::Proxy => "proxy",
            Role::Database => "base de données",
            Role::Cache => "cache",
            Role::Queue => "file de messages",
            Role::Storage => "stockage",
            Role::Search => "recherche",
            Role::Mail => "e-mail de test",
            Role::Antivirus => "antivirus",
            Role::Monitoring => "supervision",
            Role::Job => "tâche ponctuelle",
            Role::Worker => "tâche de fond",
            Role::Other => "service",
        }
    }
}

/// Images connues, par prefixe du dernier segment du nom (sans etiquette).
const KNOWN_IMAGES: &[(&str, Role)] = &[
    ("postgres", Role::Database),
    ("postgis", Role::Database),
    ("pgbouncer", Role::Database),
    ("pgpool", Role::Database),
    ("timescaledb", Role::Database),
    ("mysql", Role::Database),
    ("mariadb", Role::Database),
    ("mongo", Role::Database),
    ("cockroach", Role::Database),
    ("clickhouse", Role::Database),
    ("couchdb", Role::Database),
    ("cassandra", Role::Database),
    ("neo4j", Role::Database),
    ("influxdb", Role::Database),
    ("surrealdb", Role::Database),
    ("redis", Role::Cache),
    ("valkey", Role::Cache),
    ("memcached", Role::Cache),
    ("keydb", Role::Cache),
    ("dragonfly", Role::Cache),
    ("rabbitmq", Role::Queue),
    ("kafka", Role::Queue),
    ("zookeeper", Role::Queue),
    ("nats", Role::Queue),
    ("activemq", Role::Queue),
    ("redpanda", Role::Queue),
    ("mosquitto", Role::Queue),
    ("minio", Role::Storage),
    ("seaweedfs", Role::Storage),
    ("localstack", Role::Storage),
    ("azurite", Role::Storage),
    ("elasticsearch", Role::Search),
    ("opensearch", Role::Search),
    ("meilisearch", Role::Search),
    ("typesense", Role::Search),
    ("solr", Role::Search),
    ("mailhog", Role::Mail),
    ("mailpit", Role::Mail),
    ("maildev", Role::Mail),
    ("smtp4dev", Role::Mail),
    ("mailcatcher", Role::Mail),
    ("clamav", Role::Antivirus),
    ("prometheus", Role::Monitoring),
    ("grafana", Role::Monitoring),
    ("loki", Role::Monitoring),
    ("promtail", Role::Monitoring),
    ("jaeger", Role::Monitoring),
    ("alertmanager", Role::Monitoring),
    ("cadvisor", Role::Monitoring),
    ("node-exporter", Role::Monitoring),
    ("otel", Role::Monitoring),
    ("opentelemetry", Role::Monitoring),
    ("nginx", Role::Proxy),
    ("caddy", Role::Proxy),
    ("traefik", Role::Proxy),
    ("haproxy", Role::Proxy),
    ("envoy", Role::Proxy),
    ("openresty", Role::Proxy),
    ("httpd", Role::Proxy),
];

/// Mots d'un nom de service (separes par `-`, `_` ou `.`).
const JOB_WORDS: &[&str] = &[
    "migrate",
    "migration",
    "migrations",
    "init",
    "seed",
    "setup",
    "bootstrap",
    "provision",
    "createbuckets",
];
const WORKER_WORDS: &[&str] = &[
    "worker",
    "workers",
    "cron",
    "scheduler",
    "queue",
    "jobs",
    "job",
    "beat",
    "celery",
    "sidekiq",
    "consumer",
];
const APP_WORDS: &[&str] = &[
    "app", "web", "webapp", "frontend", "front", "site", "www", "ui", "client",
];
const SERVER_WORDS: &[&str] = &["server", "api", "backend"];
const PROXY_WORDS: &[&str] = &[
    "nginx", "caddy", "proxy", "traefik", "gateway", "haproxy", "ingress",
];
/// Noms de services d'infrastructure sans `build` ni image reconnue.
const INFRA_NAMES: &[(&str, Role)] = &[
    ("db", Role::Database),
    ("database", Role::Database),
    ("cache", Role::Cache),
    ("mq", Role::Queue),
    ("broker", Role::Queue),
    ("mail", Role::Mail),
    ("smtp", Role::Mail),
];

/// Service analyse.
#[derive(Debug)]
pub struct Service {
    pub name: String,
    pub role: Role,
    pub ports: Vec<u16>,
    pub build: bool,
    pub healthcheck: bool,
    /// Image sans registre, etiquette ni digest (aucune si `${…}`).
    pub image: Option<String>,
    pub score: i32,
    pub recommended: bool,
    /// Indication courte : « port 3000 · build », « postgres · base de
    /// données ».
    pub hint: String,
}

/// Port d'une entree `ports`/`expose` : port du conteneur (dernier champ
/// `:`), sans protocole, premier d'une plage.
fn port_of(entry: &Value) -> Option<u16> {
    match entry {
        Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
        Value::String(s) => {
            let s = s.split('/').next()?;
            let last = s.rsplit(':').next()?;
            let first = last.split('-').next()?;
            first.trim().parse::<u16>().ok()
        }
        Value::Object(long) => long.get("target").and_then(port_of),
        _ => None,
    }
    .filter(|p| *p != 0)
}

/// Port lu dans une valeur de `PORT` : nombre litteral, ou defaut d'une
/// variable (`${PORT:-3000}`, `${PORT-3000}`). Rien d'autre n'est lu.
fn port_value(v: &Value) -> Option<u16> {
    let text = match v {
        Value::Number(n) => return n.as_u64().and_then(|n| u16::try_from(n).ok()),
        Value::String(s) => s.trim(),
        _ => return None,
    };
    let digits = match text.strip_prefix("${").and_then(|t| t.strip_suffix('}')) {
        Some(inner) => inner.split_once(":-").or_else(|| inner.split_once('-'))?.1,
        None => text,
    };
    digits.parse::<u16>().ok().filter(|p| *p != 0)
}

/// Port de la variable `PORT` du service (table ou liste `PORT=…`).
fn env_port(service: &Value) -> Option<u16> {
    match service.get("environment")? {
        Value::Object(map) => map.get("PORT").and_then(port_value),
        Value::Array(list) => list.iter().find_map(|e| {
            let (k, v) = e.as_str()?.split_once('=')?;
            (k.trim() == "PORT").then(|| port_value(&Value::String(v.to_string())))?
        }),
        _ => None,
    }
}

/// Healthcheck : `None` (absent ou desactive), `Some(true)` si HTTP.
fn healthcheck(service: &Value) -> Option<bool> {
    let hc = service.get("healthcheck")?.as_object()?;
    if hc.get("disable").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let test = match hc.get("test")? {
        Value::String(s) => s.to_ascii_lowercase(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase(),
        _ => return None,
    };
    if test.trim() == "none" {
        return None;
    }
    Some(
        ["http://", "https://", "curl", "wget"]
            .iter()
            .any(|k| test.contains(k)),
    )
}

/// Image sans registre, etiquette ni digest ; `None` si elle depend d'une
/// variable.
fn image_name(raw: &str) -> Option<String> {
    if raw.contains('$') || raw.trim().is_empty() {
        return None;
    }
    let raw = raw.split('@').next()?;
    let mut segments: Vec<&str> = raw.split('/').collect();
    if segments.len() > 1 {
        let first = segments[0];
        if first.contains('.') || first.contains(':') || first == "localhost" {
            segments.remove(0);
        }
    }
    let last = segments.pop()?;
    let last = last.split(':').next()?;
    segments.push(last);
    let name = segments.join("/").to_ascii_lowercase();
    (!name.is_empty() && name.chars().count() <= MAX_IMAGE_CHARS).then_some(name)
}

fn words(name: &str) -> Vec<String> {
    name.to_ascii_lowercase()
        .split(['-', '_', '.'])
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

fn has_word(words: &[String], list: &[&str]) -> bool {
    words.iter().any(|w| list.contains(&w.as_str()))
}

fn known_image(image: &str) -> Option<Role> {
    let last = image.rsplit('/').next().unwrap_or(image);
    KNOWN_IMAGES
        .iter()
        .find(|(prefix, _)| last.starts_with(prefix))
        .map(|(_, role)| *role)
}

fn depends_on(service: &Value) -> Vec<String> {
    match service.get("depends_on") {
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::Object(map)) => map.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `restart: "no"` (ou `false`, forme YAML 1.1 de `no`).
fn runs_once(service: &Value) -> bool {
    match service.get("restart") {
        Some(Value::String(s)) => s.eq_ignore_ascii_case("no"),
        Some(Value::Bool(false)) => true,
        _ => false,
    }
}

/// Services du document, du plus probable au moins probable. Noms invalides
/// ecartes ; plus de [`MAX_SERVICES`] services : `TooManyServices`.
pub fn analyze(doc: &Value) -> Result<Vec<Service>, ParseError> {
    let Some(all) = doc.get("services").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let mut services: HashMap<&str, &Value> = HashMap::new();
    for (name, s) in all {
        if shared::validate::compose_service(name).is_ok() {
            if services.len() == MAX_SERVICES {
                return Err(ParseError::TooManyServices);
            }
            services.insert(name.as_str(), s);
        }
    }
    let mut names: Vec<&str> = services.keys().copied().collect();
    names.sort_unstable();
    let deps: Vec<(&str, Vec<String>)> = names
        .iter()
        .map(|name| {
            let mut d = depends_on(services[name]);
            d.retain(|n| n != name && services.contains_key(n.as_str()));
            d.sort();
            d.dedup();
            (*name, d)
        })
        .collect();
    // Dependants comptes une fois pour toutes (lineaire, pas n²).
    let mut dependents_of: HashMap<&str, usize> = HashMap::new();
    for (_, d) in &deps {
        for n in d {
            if let Some((key, _)) = services.get_key_value(n.as_str()) {
                *dependents_of.entry(*key).or_default() += 1;
            }
        }
    }
    let built = |name: &str| {
        services
            .get(name)
            .is_some_and(|s| s.get("build").is_some_and(|b| !b.is_null()))
    };

    let mut out: Vec<Service> = deps
        .iter()
        .map(|(name, own_deps)| {
            let s = services[name];
            let w = words(name);
            let build = s.get("build").is_some_and(|b| !b.is_null());
            let image = s.get("image").and_then(Value::as_str).and_then(image_name);
            let published: Vec<u16> = s
                .get("ports")
                .and_then(Value::as_array)
                .map(|l| l.iter().filter_map(port_of).collect())
                .unwrap_or_default();
            let exposed: Vec<u16> = s
                .get("expose")
                .and_then(Value::as_array)
                .map(|l| l.iter().filter_map(port_of).collect())
                .unwrap_or_default();
            let port_env = env_port(s);
            let mut ports: Vec<u16> = Vec::new();
            for p in published.iter().chain(&exposed).chain(port_env.iter()) {
                if !ports.contains(p) && ports.len() < 8 {
                    ports.push(*p);
                }
            }
            let hc = healthcheck(s);
            let dependents = dependents_of.get(name).copied().unwrap_or(0);

            let image_role = image.as_deref().and_then(known_image);
            let role = if runs_once(s) || has_word(&w, JOB_WORDS) {
                Role::Job
            } else if let Some(role) = image_role.filter(|r| r.is_infra()) {
                role
            } else if has_word(&w, WORKER_WORDS) {
                Role::Worker
            } else if image_role == Some(Role::Proxy) {
                Role::Proxy
            } else if let Some((_, role)) = (!build)
                .then(|| INFRA_NAMES.iter().find(|(n, _)| w.iter().any(|x| x == n)))
                .flatten()
            {
                *role
            } else if build || has_word(&w, APP_WORDS) || has_word(&w, SERVER_WORDS) {
                Role::App
            } else {
                Role::Other
            };

            let mut score = 0i32;
            if ports.iter().any(|p| HTTP_PORTS.contains(p)) {
                score += 40;
            } else if ports.contains(&443) {
                score += 10;
            } else if !ports.is_empty() {
                score += 15;
            } else {
                score -= 30;
            }
            if port_env.is_some() {
                score += 10;
            }
            score += match hc {
                Some(true) => 20,
                Some(false) => 3,
                None => 0,
            };
            if build {
                score += 25;
            }
            if has_word(&w, APP_WORDS) {
                score += 20;
            } else if has_word(&w, SERVER_WORDS) {
                score += 12;
            } else if has_word(&w, PROXY_WORDS) {
                score += 15;
            }
            if role == Role::Proxy && own_deps.iter().any(|d| built(d)) {
                score += 30;
            }
            if role.is_infra() {
                score -= 80;
            }
            score -= match role {
                Role::Job => 60,
                Role::Worker => 40,
                _ => 0,
            };
            score += (3 * own_deps.len() as i32).min(15);
            score -= (5 * dependents as i32).min(20);
            if s.get("profiles")
                .and_then(Value::as_array)
                .is_some_and(|p| !p.is_empty())
            {
                score -= 10;
            }

            let mut hint = hint(
                role,
                &ports,
                build,
                hc == Some(true),
                image.as_deref(),
                name,
            );
            if !published.is_empty() {
                hint.push_str(" · ports refusés, utilisez expose");
            }
            Service {
                name: (*name).to_string(),
                hint: bounded(hint),
                role,
                ports,
                build,
                healthcheck: hc.is_some(),
                image,
                score,
                recommended: false,
            }
        })
        .collect();
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.name.cmp(&b.name)));
    if let Some(first) = out.first_mut()
        && first.score > 0
    {
        first.recommended = true;
    }
    Ok(out)
}

/// Indication bornee a [`MAX_HINT_CHARS`] caracteres (coupee par « … »).
fn bounded(hint: String) -> String {
    if hint.chars().count() <= MAX_HINT_CHARS {
        return hint;
    }
    let mut cut: String = hint.chars().take(MAX_HINT_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// Indication courte affichee a cote du service.
fn hint(
    role: Role,
    ports: &[u16],
    build: bool,
    http_hc: bool,
    image: Option<&str>,
    name: &str,
) -> String {
    let short = image.map(|i| i.rsplit('/').next().unwrap_or(i));
    if role.is_infra() {
        return format!("{} · {}", short.unwrap_or(name), role.label());
    }
    let mut parts: Vec<String> = Vec::new();
    match ports {
        [] => {}
        [one] => parts.push(format!("port {one}")),
        many => parts.push(format!(
            "ports {}",
            many.iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
    if build {
        parts.push("build".into());
    } else if let Some(short) = short
        && role != Role::Proxy
    {
        parts.push(short.to_string());
    }
    if http_hc {
        parts.push("healthcheck HTTP".into());
    }
    if matches!(role, Role::Proxy | Role::Job | Role::Worker) {
        parts.push(role.label().into());
    }
    if parts.is_empty() {
        parts.push(if ports.is_empty() {
            "aucun port".into()
        } else {
            role.label().into()
        });
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFERENCE: &str = include_str!("../../../tests/fixtures/compose-reference.yml");

    fn names(found: &Found) -> Vec<&str> {
        found.files.iter().map(|(p, _)| p.as_str()).collect()
    }

    #[test]
    fn compose_names_are_recognised_case_insensitively() {
        for (name, kind) in [
            ("compose.yaml", FileKind::Canonical),
            ("compose.yml", FileKind::Canonical),
            ("docker-compose.yml", FileKind::Canonical),
            ("Docker-Compose.YAML", FileKind::Canonical),
            ("compose.prod.yml", FileKind::Variant),
            ("docker-compose.dokploy.yml", FileKind::Variant),
            ("app.compose.yaml", FileKind::Variant),
            ("docker-compose.override.yml", FileKind::Override),
            ("compose.override.yaml", FileKind::Override),
        ] {
            assert_eq!(compose_kind(name), Some(kind), "{name}");
        }
        for name in [
            "compose.json",
            "compose.yml.bak",
            "mycompose.yml",
            "compose..yml",
            "docker-compose.",
            ".compose.yml",
            "compose.y ml",
            "values.yaml",
        ] {
            assert_eq!(compose_kind(name), None, "{name}");
        }
    }

    #[test]
    fn root_and_canonical_names_come_first_override_never_default() {
        let found = select_files([
            "deploy/compose.yml",
            "docker-compose.override.yml",
            "docker-compose.dokploy.yml",
            "src/app.ts",
            "docker-compose.yml",
            "compose.prod.yml",
            "deploy/compose.prod.yml",
        ]);
        assert_eq!(
            names(&found),
            [
                "docker-compose.yml",
                "compose.prod.yml",
                "docker-compose.dokploy.yml",
                "docker-compose.override.yml",
                "deploy/compose.yml",
                "deploy/compose.prod.yml",
            ]
        );
        assert_eq!(found.default_path.as_deref(), Some("docker-compose.yml"));
        assert!(!found.capped);

        let only_override = select_files(["docker-compose.override.yml", "README.md"]);
        assert_eq!(names(&only_override), ["docker-compose.override.yml"]);
        assert_eq!(only_override.default_path, None);

        assert_eq!(
            select_files(["compose.yaml", "docker-compose.yml"])
                .default_path
                .as_deref(),
            Some("compose.yaml")
        );
    }

    #[test]
    fn ignored_folders_depth_and_cap() {
        let found = select_files([
            "node_modules/x/compose.yml",
            "web/node_modules/compose.yml",
            ".git/compose.yml",
            "vendor/compose.yml",
            "dist/compose.yml",
            "build/compose.yml",
            ".next/compose.yml",
            "a/b/c/d/compose.yml",
            "a/b/c/d/e/compose.yml",
            "bad path/compose.yml",
            "../compose.yml",
        ]);
        assert_eq!(names(&found), ["a/b/c/d/compose.yml"]);

        let many: Vec<String> = (0..80).map(|i| format!("s{i:02}/compose.yml")).collect();
        let found = select_files(many.iter().map(String::as_str));
        assert_eq!(found.files.len(), MAX_FILES);
        assert!(found.capped);
        assert_eq!(found.files[0].0, "s00/compose.yml");
    }

    #[test]
    fn parse_applies_merge_keys_and_tags() {
        let doc = parse(REFERENCE).unwrap();
        let app = &doc["services"]["app"];
        assert!(app.get("<<").is_none());
        assert_eq!(app["build"]["target"], "runner");
        assert_eq!(app["restart"], "unless-stopped");
        assert_eq!(doc["services"]["worker"]["environment"]["PORT"], "3000");

        let tagged =
            parse("services:\n  web:\n    ports: !reset []\n    image: !!str nginx\n").unwrap();
        assert_eq!(tagged["services"]["web"]["image"], "nginx");
    }

    #[test]
    fn parse_refuses_invalid_and_alias_bombs() {
        assert_eq!(parse("services: [a\n"), Err(ParseError::Invalid));
        assert_eq!(parse("- a\n- b\n"), Err(ParseError::Invalid));
        // Amplification lineaire : une ancre de 4 000 elements reprise
        // 4 000 fois (16 millions de noeuds pour 30 Kio).
        let mut bomb = String::from("a: &a [");
        bomb.push_str(&"x,".repeat(4_000));
        bomb.push_str("x]\nb: [");
        bomb.push_str(&"*a,".repeat(4_000));
        bomb.push_str("*a]\n");
        assert_eq!(parse(&bomb), Err(ParseError::TooComplex));
        // « Billion laughs » classique.
        let mut laughs = String::from("l0: &l0 [lol,lol,lol,lol,lol,lol,lol,lol,lol]\n");
        for i in 1..9 {
            let p = i - 1;
            laughs.push_str(&format!(
                "l{i}: &l{i} [*l{p},*l{p},*l{p},*l{p},*l{p},*l{p},*l{p},*l{p},*l{p}]\n"
            ));
        }
        assert!(parse(&laughs).is_err());
        // Profondeur bornee.
        let deep = format!("{}{}", "[".repeat(1_000), "]".repeat(1_000));
        assert!(parse(&deep).is_err());
    }

    fn analyzed(text: &str) -> Vec<Service> {
        analyze(&parse(text).unwrap()).unwrap()
    }

    #[test]
    fn reference_file_recommends_app_then_worker() {
        let services = analyzed(REFERENCE);
        let order: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(order[0], "app", "{order:?}");
        assert_eq!(order[1], "worker", "{order:?}");
        assert_eq!(services.len(), 11);
        let app = &services[0];
        assert!(app.recommended);
        assert!(services[1..].iter().all(|s| !s.recommended));
        assert_eq!(app.role, Role::App);
        assert_eq!(app.ports, [3000]);
        assert!(app.build && app.healthcheck);
        assert_eq!(app.hint, "port 3000 · build · healthcheck HTTP");
        assert_eq!(services[1].role, Role::Worker);
        let pg = services.iter().find(|s| s.name == "postgres").unwrap();
        assert_eq!(pg.role, Role::Database);
        assert_eq!(pg.hint, "postgres · base de données");
        assert_eq!(pg.image.as_deref(), Some("postgres"));
        for (name, role) in [
            ("db-init", Role::Job),
            ("migrate", Role::Job),
            ("db-grants", Role::Job),
            ("pgbouncer", Role::Database),
            ("redis", Role::Cache),
            ("minio", Role::Storage),
            ("clamav", Role::Antivirus),
            ("mailhog", Role::Mail),
        ] {
            let s = services.iter().find(|s| s.name == name).unwrap();
            assert_eq!(s.role, role, "{name}");
            assert!(s.score < services[1].score, "{name} avant worker");
        }
        // Aucune valeur de variable ne ressort.
        let all = format!("{services:?}");
        assert!(!all.contains("sentinel"), "{all}");
    }

    #[test]
    fn published_ports_long_syntax_and_port_variable() {
        let services = analyzed(
            "services:\n\
             \x20 db:\n    image: mysql:8\n    ports: ['3306:3306']\n\
             \x20 site:\n    image: ghcr.io/acme/site:1.2\n    ports:\n      - target: 8080\n        published: 80\n\
             \x20 api:\n    build: .\n    environment: ['PORT=${PORT:-5000}']\n",
        );
        let site = services.iter().find(|s| s.name == "site").unwrap();
        assert_eq!(site.ports, [8080]);
        assert_eq!(site.image.as_deref(), Some("acme/site"));
        let api = services.iter().find(|s| s.name == "api").unwrap();
        assert_eq!(api.ports, [5000]);
        assert_eq!(services.last().unwrap().name, "db");
        assert!(services[0].recommended);
    }

    #[test]
    fn proxy_in_front_of_the_app_is_preferred() {
        let services = analyzed(
            "services:\n\
             \x20 app:\n    build: .\n    expose: ['3000']\n\
             \x20 nginx:\n    image: nginx:1.27\n    ports: ['80:80', '443:443']\n    depends_on: [app]\n",
        );
        assert_eq!(services[0].name, "nginx");
        assert_eq!(services[0].role, Role::Proxy);
        assert_eq!(services[0].ports, [80, 443]);
        assert_eq!(
            services[0].hint,
            "ports 80, 443 · proxy · ports refusés, utilisez expose"
        );
    }

    #[test]
    fn only_infrastructure_means_no_recommendation() {
        let services = analyzed(
            "services:\n  redis:\n    image: redis:7\n  postgres:\n    image: postgres:16\n",
        );
        assert_eq!(services.len(), 2);
        assert!(services.iter().all(|s| !s.recommended));
        assert!(analyzed("name: x\n").is_empty());
        assert!(analyzed("services: 3\n").is_empty());
    }

    #[test]
    fn private_registry_and_variables_never_leak_in_image() {
        let services = analyzed(
            "services:\n\
             \x20 a:\n    image: registry.internal.example:5000/team/app@sha256:abcd\n\
             \x20 b:\n    image: ${REGISTRY}/app:${TAG}\n\
             \x20 c:\n    image: localhost/tool:1\n",
        );
        let get = |n: &str| services.iter().find(|s| s.name == n).unwrap();
        assert_eq!(get("a").image.as_deref(), Some("team/app"));
        assert_eq!(get("b").image, None);
        assert_eq!(get("c").image.as_deref(), Some("tool"));
    }

    #[test]
    fn nested_merges_are_applied_first() {
        let doc = parse(concat!(
            "x-common: &common\n",
            "  restart: always\n",
            "  expose: ['3000']\n",
            "x-base: &base\n",
            "  <<: *common\n",
            "  build: .\n",
            "  restart: on-failure\n",
            "services:\n",
            "  app:\n",
            "    <<: *base\n",
        ))
        .unwrap();
        let app = &doc["services"]["app"];
        assert_eq!(app["build"], ".");
        assert_eq!(app["expose"], serde_json::json!(["3000"]));
        // La cle de la table fusionnee l'emporte sur celle qu'elle fusionne.
        assert_eq!(app["restart"], "on-failure");
        assert!(app.get("<<").is_none());
        assert!(doc["x-base"].get("<<").is_none());
    }

    #[test]
    fn invalid_service_names_are_ignored() {
        let services = analyzed(concat!(
            "services:\n",
            "  'bad name': {}\n",
            "  '-x': {}\n",
            "  'é': {}\n",
            "  web:\n",
            "    build: .\n",
        ));
        let names: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["web"]);
    }

    #[test]
    fn service_count_is_capped() {
        let file = |n: usize| {
            let mut f = String::from("services:\n");
            for i in 0..n {
                f.push_str(&format!("  s{i}: {{}}\n"));
            }
            f
        };
        let services = analyze(&parse(&file(MAX_SERVICES)).unwrap()).unwrap();
        assert_eq!(services.len(), MAX_SERVICES);
        assert_eq!(
            analyze(&parse(&file(MAX_SERVICES + 1)).unwrap()).unwrap_err(),
            ParseError::TooManyServices
        );
        // Noms invalides hors du compte.
        let mut f = file(MAX_SERVICES);
        f.push_str("  'not valid': {}\n");
        assert!(analyze(&parse(&f).unwrap()).is_ok());
    }

    #[test]
    fn dense_dependencies_stay_fast() {
        // 200 services qui dependent chacun de tous les autres.
        let names: Vec<String> = (0..MAX_SERVICES).map(|i| format!("s{i}")).collect();
        let mut f = String::from("services:\n");
        for n in &names {
            f.push_str(&format!("  {n}:\n    depends_on: [{}]\n", names.join(", ")));
        }
        let start = std::time::Instant::now();
        let services = analyze(&parse(&f).unwrap()).unwrap();
        assert_eq!(services.len(), MAX_SERVICES);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn image_and_hint_are_bounded() {
        let long = "a".repeat(MAX_IMAGE_CHARS + 1);
        let fits = "b".repeat(MAX_IMAGE_CHARS);
        let services = analyzed(&format!(
            "services:\n  x:\n    image: {long}\n  y:\n    image: {fits}\n    \
             expose: ['1', '2', '3', '4', '5', '6', '7', '8']\n",
        ));
        let get = |n: &str| services.iter().find(|s| s.name == n).unwrap();
        assert_eq!(get("x").image, None);
        assert_eq!(get("y").image.as_deref(), Some(fits.as_str()));
        let hint = &get("y").hint;
        assert_eq!(hint.chars().count(), MAX_HINT_CHARS, "{hint}");
        assert!(hint.ends_with('…'));
    }

    #[test]
    fn published_ports_give_no_bonus_and_a_warning() {
        let services = analyzed(concat!(
            "services:\n",
            "  a:\n",
            "    build: .\n",
            "    ports: ['3000:3000']\n",
            "  b:\n",
            "    build: .\n",
            "    expose: ['3000']\n",
        ));
        let get = |n: &str| services.iter().find(|s| s.name == n).unwrap();
        assert_eq!(get("a").score, get("b").score);
        assert_eq!(
            get("a").hint,
            "port 3000 · build · ports refusés, utilisez expose"
        );
        assert_eq!(get("b").hint, "port 3000 · build");
    }
}
