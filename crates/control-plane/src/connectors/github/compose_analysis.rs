//! Analyse d'un fichier Compose avant le premier deploiement (assistant
//! « Nouveau projet », regles B2/B4 de l'etude des Compose reels).
//! Fonctions pures, sans reseau : la route `compose-analysis` (`scan`) leur
//! passe le fichier, les Dockerfiles et les noms de `.env.example` lus sur
//! GitHub.
//!
//! # Ce qui sort
//! - les variables `${…}` par forme (`:?`, `?`, `:-`, `:+`, nue) et par lieu
//!   (`service.cle`), obligatoires d'abord ; ni leur valeur, ni leur defaut ;
//! - les `env_file` attendus (presence dans l'arbre du commit) ;
//! - les etages `build.target` et leur presence dans le Dockerfile ;
//! - les points de politique prevus, classes gardé / retiré / converti / à
//!   confirmer / refusé / pas encore pris en charge, avec la raison, une
//!   alternative et ce que l'agent fait aujourd'hui s'il ne le fait pas
//!   encore (adaptateur a venir) ;
//! - les services candidats, leur port et le domaine suggere, dans l'ordre de
//!   confiance B4 (label Traefik, `expose`, `ports`, healthcheck, `PORT`,
//!   `EXPOSE` du Dockerfile).
//!
//! # Contenu hostile
//! - Fichier lu par `detect::parse` (256 Kio, budget de noeuds et d'octets
//!   apres expansion des alias, profondeur bornee) ; services comptes par
//!   `detect::analyze` (200 au plus).
//! - `${…}` jamais evalue : les seuls defauts lus servent a deviner un port
//!   ou un domaine, et ne sortent jamais tels quels.
//! - Balayage lineaire des references (une reference non fermee arrete la
//!   lecture de la chaine), imbrication bornee a [`MAX_NEST`].
//! - Tout texte du fichier recopie (lieux, cles) passe par
//!   `shared::text::shown` : controles et caracteres invisibles montres `?`,
//!   longueur bornee.
//! - Aucun Dockerfile dont le nom ne contient pas `dockerfile` ou
//!   `containerfile` n'est demande (jamais `.env`), [`MAX_DOCKERFILES`] au
//!   plus.
//!
//! Les listes de l'agent (cles acceptees et refusees, options de securite et
//! de montage, alias) viennent de `shared::compose_rules`, comme pour
//! `compose_policy` ; les phrases et les regles cibles B2 vivent ici. `today`
//! dit ce que fait l'agent tant que l'adaptateur (tache T3) et
//! l'interpolation par Ciphera ne sont pas livres.
//!
//! Toutes les listes renvoyees sont bornees (`MAX_*`, `truncated`) ; la
//! route refuse en plus une analyse serialisee de plus de
//! [`MAX_ANALYSIS_BYTES`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use api_types::github::{
    ComposeAction, ComposeAnalysis, ComposeBuildArg, ComposeBuildArgSource, ComposeBuildTarget,
    ComposeCandidate, ComposeCandidateKind, ComposeEnvFile, ComposeNotice, ComposePoint,
    ComposePortSource, ComposeVarClass, ComposeVarForm, ComposeVarNeed, ComposeVarToday,
    ComposeVariable, ExpectedDatabaseView,
};
use serde_json::Value;
use shared::compose_rules::{
    self as rules, BUILD_DENIED, BUILD_KEYS, BuildArgEntry, Finding, IGNORED_NETWORK_KEYS,
    MAX_ALIASES, MOUNT_OPTIONS, ROOT_KEYS, SECURITY_OPTS, SERVICE_DENIED, SERVICE_KEYS, Template,
    TemplateOp, is_empty, valid_alias,
};
use shared::databases::Engine;

use super::database_detect;
use super::detect::{self, HTTP_PORTS, ParseError, Role};
use super::env_hints::{self, FileHints};
use crate::domain::secret_gen::{self, Class, Facts};

/// Dockerfiles lus au plus (services construits).
pub const MAX_DOCKERFILES: usize = 4;
/// Taille maximale d'un Dockerfile lu.
pub const MAX_DOCKERFILE_BYTES: u64 = 128 * 1024;
/// Taille maximale de `.env.example` lu (noms seulement).
pub const MAX_ENV_EXAMPLE_BYTES: u64 = 64 * 1024;
/// Variables renvoyees au plus.
pub const MAX_VARIABLES: usize = 200;
/// Lieux au plus par variable.
pub const MAX_PLACES: usize = 8;
/// Points de politique renvoyes au plus.
pub const MAX_POINTS: usize = 300;
/// Caracteres au plus d'un texte du fichier recopie.
pub const MAX_TEXT: usize = 96;
/// Imbrication au plus des defauts (`${A:-${B:-…}}`).
pub const MAX_NEST: usize = 4;
/// Fichiers `env_file` distincts renvoyes au plus.
pub const MAX_ENV_FILES: usize = 64;
/// Services au plus par fichier `env_file`.
pub const MAX_ENV_FILE_SERVICES: usize = 16;
/// Services candidats renvoyes au plus.
pub const MAX_CANDIDATES: usize = 32;
/// Etages `build.target` renvoyes au plus.
pub const MAX_BUILD_TARGETS: usize = 32;
/// Remarques renvoyees au plus.
pub const MAX_NOTICES: usize = 40;
/// Taille au plus de l'analyse serialisee : au-dela, la route repond
/// « fichier trop complexe » (filet si une borne ci-dessus manquait).
pub const MAX_ANALYSIS_BYTES: usize = 256 * 1024;
/// References lues au plus dans tout le fichier.
const MAX_REFS: usize = 20_000;
/// Remarques « defaut qui ressemble a un secret » au plus.
const MAX_SECRET_DEFAULT_NOTICES: usize = 10;
/// Arguments de build au plus dans la reponse.
const MAX_BUILD_ARG_LIST: usize = 256;

/// Capacites permises par l'agent (R61) : profil Docker moins les retraits
/// de Ciphera.
const ALLOWED_CAPS: &[&str] = &[
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "KILL",
    "SETGID",
    "SETUID",
    "NET_BIND_SERVICE",
    "SYS_CHROOT",
    "SETFCAP",
];

/// Prefixes de labels d'autres outils (proxy, mise a jour automatique).
const FOREIGN_LABELS: &[&str] = &[
    "traefik.",
    "com.dokploy.",
    "coolify.",
    "caddy",
    "com.centurylinklabs.watchtower.",
];

/// Ports d'infrastructure connue : jamais publies.
const INFRA_PORTS: &[u16] = &[
    5432, 6432, 3306, 6379, 27017, 9000, 9001, 5672, 15672, 9200, 9300, 11211, 2181, 9092, 4222,
    1883, 7700, 8108, 3310, 1025, 8025,
];

/// Images d'outils de developpement (dernier segment, prefixe).
const DEV_TOOLS: &[(&str, &str)] = &[
    ("mailhog", "capture des e-mails"),
    ("mailpit", "capture des e-mails"),
    ("maildev", "capture des e-mails"),
    ("smtp4dev", "capture des e-mails"),
    ("mailcatcher", "capture des e-mails"),
    ("adminer", "console de base de données"),
    ("phpmyadmin", "console de base de données"),
    ("pgadmin", "console de base de données"),
    ("dpage/pgadmin", "console de base de données"),
    ("redis-commander", "console Redis"),
    ("mongo-express", "console MongoDB"),
];

/// Cles de service refusees : (cle, raison, alternative).
const REFUSED_KEYS: &[(&str, &str, &str)] = &[
    (
        "privileged",
        "Donne au conteneur la main sur le serveur.",
        "Retirez-le ; demandez seulement les capacités utiles (cap_add).",
    ),
    (
        "network_mode",
        "Sortirait le service du réseau privé du projet (filtrage et isolement).",
        "Retirez-le : les services du projet se joignent par leur nom.",
    ),
    (
        "pid",
        "Partage des processus avec le serveur ou un autre conteneur.",
        "Retirez-le.",
    ),
    (
        "ipc",
        "Partage de mémoire avec le serveur ou un autre conteneur.",
        "Retirez-le.",
    ),
    (
        "devices",
        "Accès direct à un périphérique du serveur.",
        "Retirez-le.",
    ),
    (
        "gpus",
        "Accès direct au matériel du serveur.",
        "Retirez-le.",
    ),
    (
        "sysctls",
        "Modifie des réglages du noyau.",
        "Retirez-le, ou réglez l'application elle-même.",
    ),
    (
        "userns_mode",
        "Change l'isolation des utilisateurs du conteneur.",
        "Retirez-le.",
    ),
    (
        "cgroup",
        "Change l'isolation des ressources.",
        "Retirez-le.",
    ),
    (
        "cgroup_parent",
        "Change l'isolation des ressources.",
        "Retirez-le.",
    ),
    (
        "runtime",
        "Change l'environnement d'exécution du conteneur.",
        "Retirez-le.",
    ),
    (
        "volumes_from",
        "Monte les volumes d'un autre conteneur, hors du projet.",
        "Déclarez un volume nommé partagé.",
    ),
    (
        "external_links",
        "Relie un conteneur hors du projet.",
        "Retirez-le : seuls les services du projet sont joignables.",
    ),
    (
        "configs",
        "Lit un fichier du serveur.",
        "Montez un fichier du dépôt en lecture seule (./x:/y:ro).",
    ),
    (
        "secrets",
        "Lit un fichier du serveur.",
        "Utilisez des variables secrètes du projet.",
    ),
    (
        "use_api_socket",
        "Donne le contrôle de Docker, donc du serveur.",
        "Retirez-le.",
    ),
    (
        "device_cgroup_rules",
        "Accès direct à un périphérique du serveur.",
        "Retirez-le.",
    ),
    (
        "uts",
        "Partage le nom de machine du serveur.",
        "Retirez-le.",
    ),
    (
        "isolation",
        "Change l'isolation du conteneur.",
        "Retirez-le.",
    ),
    (
        "provider",
        "Lance un programme sur le serveur.",
        "Retirez-le.",
    ),
    (
        "post_start",
        "Commande lancée avec des droits élevés au démarrage.",
        "Placez la commande dans l'image ou dans command.",
    ),
    (
        "pre_stop",
        "Commande lancée avec des droits élevés à l'arrêt.",
        "Gérez l'arrêt dans l'application (signal stop_signal).",
    ),
    (
        "label_file",
        "Lit un fichier du serveur.",
        "Écrivez les étiquettes dans labels.",
    ),
];

// --- references ${…} ------------------------------------------------------------

/// Reference `${…}` ou `$X` d'une valeur du fichier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ref {
    pub name: String,
    pub form: ComposeVarForm,
    /// Texte du defaut ou de l'alternative : jamais renvoye.
    default: Option<String>,
}

/// Nom de variable de Compose (`[A-Za-z_][A-Za-z0-9_]*`, 128 au plus).
fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=128).contains(&b.len())
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn name_end(b: &[u8], from: usize) -> usize {
    let mut j = from;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
        j += 1;
    }
    j
}

/// Accolade fermante de `${…}` a partir de `from` (imbrication comptee,
/// `$$` saute).
fn closing(b: &[u8], from: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut k = from;
    while k < b.len() {
        match b[k] {
            b'$' if b.get(k + 1) == Some(&b'$') => {
                k += 2;
                continue;
            }
            b'$' if b.get(k + 1) == Some(&b'{') => {
                depth += 1;
                k += 2;
                continue;
            }
            b'}' if depth == 0 => return Some(k),
            b'}' => depth -= 1,
            _ => {}
        }
        k += 1;
    }
    None
}

fn scan(s: &str, depth: usize, out: &mut Vec<Ref>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && out.len() < MAX_REFS {
        if b[i] != b'$' {
            i += 1;
            continue;
        }
        match b.get(i + 1) {
            Some(b'$') => i += 2,
            Some(b'{') => {
                let start = i + 2;
                let j = name_end(b, start);
                let name = &s[start..j];
                if !valid_name(name) {
                    i += 2;
                    continue;
                }
                let (form, op) = match &b[j..] {
                    [b'}', ..] => {
                        out.push(Ref {
                            name: name.to_string(),
                            form: ComposeVarForm::Bare,
                            default: None,
                        });
                        i = j + 1;
                        continue;
                    }
                    [b':', b'?', ..] => (ComposeVarForm::RequiredNonEmpty, 2),
                    [b'?', ..] => (ComposeVarForm::Required, 1),
                    [b':', b'-', ..] => (ComposeVarForm::Default, 2),
                    [b'-', ..] => (ComposeVarForm::Default, 1),
                    [b':', b'+', ..] => (ComposeVarForm::Alternative, 2),
                    [b'+', ..] => (ComposeVarForm::Alternative, 1),
                    _ => {
                        i += 2;
                        continue;
                    }
                };
                let body_start = j + op;
                // Non fermee : Compose refuserait le fichier ; la suite de la
                // chaine n'est pas lue (balayage lineaire).
                let Some(end) = closing(b, body_start) else {
                    return;
                };
                let body = &s[body_start..end];
                let defaulted =
                    matches!(form, ComposeVarForm::Default | ComposeVarForm::Alternative);
                out.push(Ref {
                    name: name.to_string(),
                    form,
                    default: defaulted.then(|| body.to_string()),
                });
                if defaulted && depth < MAX_NEST {
                    scan(body, depth + 1, out);
                }
                i = end + 1;
            }
            Some(c) if c.is_ascii_alphabetic() || *c == b'_' => {
                let j = name_end(b, i + 1);
                let name = &s[i + 1..j];
                if valid_name(name) {
                    out.push(Ref {
                        name: name.to_string(),
                        form: ComposeVarForm::Bare,
                        default: None,
                    });
                }
                i = j;
            }
            _ => i += 1,
        }
    }
}

/// References d'une valeur, defauts imbriques compris. `$$` est un `$`
/// litteral (jamais une reference).
pub fn refs(s: &str) -> Vec<Ref> {
    let mut out = Vec::new();
    scan(s, 0, &mut out);
    out
}

/// Valeur apres remplacement des seuls defauts (`${X:-d}`, `${X-d}`) et de
/// `$$` ; `None` si elle depend d'une variable sans defaut ou depasse 256
/// octets. Sert a deviner un port ou un domaine, jamais renvoye tel quel.
fn with_defaults(s: &str, depth: usize) -> Option<String> {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut literal = 0;
    while i < b.len() {
        if b[i] != b'$' {
            i += 1;
            continue;
        }
        out.push_str(&s[literal..i]);
        match b.get(i + 1) {
            Some(b'$') => {
                out.push('$');
                i += 2;
            }
            Some(b'{') => {
                let j = name_end(b, i + 2);
                let op = match &b[j..] {
                    [b':', b'-', ..] => 2,
                    [b'-', ..] => 1,
                    _ => return None,
                };
                let end = closing(b, j + op)?;
                if depth >= MAX_NEST {
                    return None;
                }
                out.push_str(&with_defaults(&s[j + op..end], depth + 1)?);
                i = end + 1;
            }
            _ => return None,
        }
        literal = i;
        if out.len() > 256 {
            return None;
        }
    }
    out.push_str(&s[literal..]);
    (out.len() <= 256).then_some(out)
}

// --- textes ---------------------------------------------------------------------

fn shown(s: &str) -> String {
    shared::text::shown(s, MAX_TEXT)
}

/// Le nom ressemble a celui d'un secret (mot de passe, jeton, cle…). Les
/// variables publiques d'un frontal (`NEXT_PUBLIC_*`, `VITE_*`) et les
/// chemins de fichier (`*_FILE`) n'en sont pas.
pub fn looks_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if upper.starts_with("NEXT_PUBLIC_")
        || upper.starts_with("VITE_")
        || upper.starts_with("PUBLIC_")
        || upper.ends_with("_FILE")
    {
        return false;
    }
    if upper.contains("DATABASE_URL") || upper.ends_with("_DSN") || upper == "DSN" {
        return true;
    }
    let words: Vec<&str> = upper.split('_').filter(|w| !w.is_empty()).collect();
    let last = words.last().copied().unwrap_or("");
    if matches!(
        last,
        "VERSION" | "ID" | "TTL" | "NAME" | "USER" | "PORT" | "HOST" | "URL" | "PATH" | "ENABLED"
    ) {
        return false;
    }
    words.iter().any(|w| {
        matches!(
            *w,
            "PASSWORD"
                | "PASSWD"
                | "PWD"
                | "PASS"
                | "SECRET"
                | "SECRETS"
                | "TOKEN"
                | "KEY"
                | "APIKEY"
                | "PRIVATE"
                | "CREDENTIAL"
                | "CREDENTIALS"
                | "SALT"
        )
    })
}

/// Cle acceptee par les variables de Ciphera (`^[A-Z_][A-Z0-9_]{0,127}$`).
fn settable(name: &str) -> bool {
    crate::domain::variables::valid_key(name)
}

// --- chemins --------------------------------------------------------------------

/// Dossier du fichier Compose (`""` a la racine).
fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// `rel` relatif a `base`, normalise ; `None` s'il sort du depot, est
/// absolu, une URL ou contient `\`.
fn join(base: &str, rel: &str) -> Option<String> {
    let rel = rel.trim();
    if rel.starts_with('/')
        || rel.starts_with('~')
        || rel.contains('\\')
        || rel.contains("://")
        || rel.starts_with("git@")
    {
        return None;
    }
    let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

/// Nom de fichier lisible comme Dockerfile (jamais `.env` ni autre fichier
/// du depot).
pub(crate) fn dockerfile_name_ok(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    !name.starts_with(".env")
        && (name.contains("dockerfile") || name.contains("containerfile"))
        && shared::validate::path(path).is_ok()
}

/// Chemin du Dockerfile d'un service construit, s'il est dans le depot.
fn dockerfile_of(compose_dir: &str, build: &Value) -> Option<String> {
    let (context, dockerfile) = match build {
        Value::String(c) => (c.as_str(), "Dockerfile"),
        Value::Object(b) => (
            b.get("context").and_then(Value::as_str).unwrap_or("."),
            b.get("dockerfile")
                .and_then(Value::as_str)
                .unwrap_or("Dockerfile"),
        ),
        _ => return None,
    };
    let context = join(compose_dir, context)?;
    join(&context, dockerfile)
}

fn services_of(doc: &Value) -> Vec<(&str, &Value)> {
    let mut out: Vec<(&str, &Value)> = doc
        .get("services")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter(|(n, _)| shared::validate::compose_service(n).is_ok())
                .map(|(n, s)| (n.as_str(), s))
                .collect()
        })
        .unwrap_or_default();
    out.sort_by_key(|(n, _)| *n);
    out
}

/// Dockerfiles a lire (services construits, par nom de service),
/// [`MAX_DOCKERFILES`] au plus, noms de Dockerfile seulement.
pub fn dockerfile_paths(doc: &Value, compose_path: &str) -> Vec<String> {
    let dir = dir_of(compose_path);
    let mut out: Vec<String> = Vec::new();
    for (_, s) in services_of(doc) {
        let Some(path) = s.get("build").and_then(|b| dockerfile_of(dir, b)) else {
            continue;
        };
        if dockerfile_name_ok(&path) && !out.contains(&path) {
            if out.len() == MAX_DOCKERFILES {
                break;
            }
            out.push(path);
        }
    }
    out
}

/// `.env.example` a cote du fichier Compose.
pub fn env_example_path(compose_path: &str) -> String {
    join(dir_of(compose_path), ".env.example").unwrap_or_else(|| ".env.example".into())
}

/// Noms de `.env.example` (`CLE=…`, `export CLE=…`) ; les valeurs sont
/// ignorees des la lecture. [`MAX_VARIABLES`] au plus.
pub fn env_example_names(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, _)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if valid_name(key) && !out.iter().any(|k| k == key) {
            out.push(key.to_string());
            if out.len() == MAX_VARIABLES {
                break;
            }
        }
    }
    out
}

// --- Dockerfile -----------------------------------------------------------------

/// Etage d'un Dockerfile : nom (minuscules) et ports `EXPOSE`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stage {
    pub name: Option<String>,
    pub exposed: Vec<u16>,
}

fn valid_stage(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
}

/// Etages d'un Dockerfile (64 au plus, 16 ports chacun). Un etage `FROM x`
/// herite des `EXPOSE` de l'etage `x`.
pub fn dockerfile_stages(text: &str) -> Vec<Stage> {
    let mut stages: Vec<Stage> = Vec::new();
    let mut logical = String::new();
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if logical.is_empty() && trimmed.starts_with('#') {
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
    for line in lines {
        let mut words = line.split_whitespace();
        let Some(instruction) = words.next() else {
            continue;
        };
        if instruction.eq_ignore_ascii_case("FROM") {
            if stages.len() == 64 {
                break;
            }
            let args: Vec<&str> = words.filter(|w| !w.starts_with("--")).collect();
            let base = args.first().map(|b| b.to_ascii_lowercase());
            let name = match args.as_slice() {
                [_, kw, name, ..] if kw.eq_ignore_ascii_case("as") => {
                    let n = name.to_ascii_lowercase();
                    valid_stage(&n).then_some(n)
                }
                _ => None,
            };
            let exposed = base
                .and_then(|b| {
                    stages
                        .iter()
                        .find(|s| s.name.as_deref() == Some(b.as_str()))
                })
                .map(|s| s.exposed.clone())
                .unwrap_or_default();
            stages.push(Stage { name, exposed });
        } else if instruction.eq_ignore_ascii_case("EXPOSE")
            && let Some(stage) = stages.last_mut()
        {
            for w in words {
                let port = w.split('/').next().unwrap_or("");
                let port = port.split('-').next().unwrap_or("");
                if let Ok(p) = port.parse::<u16>()
                    && p != 0
                    && !stage.exposed.contains(&p)
                    && stage.exposed.len() < 16
                {
                    stage.exposed.push(p);
                }
            }
        }
    }
    stages
}

// --- contexte -------------------------------------------------------------------

/// Ce que la route a lu a cote du fichier Compose.
#[derive(Debug, Default)]
pub struct Context {
    /// Dockerfile demande -> contenu (`None` : introuvable, trop gros ou
    /// illisible).
    pub dockerfiles: HashMap<String, Option<String>>,
    /// Fichiers de l'arbre du commit (`None` : inconnu).
    pub tree: Option<HashSet<String>>,
    /// L'arbre lu est incomplet (tronque par GitHub).
    pub tree_truncated: bool,
    /// Noms de `.env.example`.
    pub env_example: Vec<String>,
    /// Indices de format des secrets (`.env.example`, schemas), faits
    /// seulement : le texte des fichiers est oublie a la lecture.
    pub hints: Vec<FileHints>,
    /// Schema d'URL de chaque variable de `.env.example`
    /// (`database_detect::env_template_schemes`, mot d'une liste fixe) : la
    /// valeur est oubliee a la lecture.
    pub env_schemes: BTreeMap<String, String>,
}

// --- analyse --------------------------------------------------------------------

#[derive(Default)]
struct VarAcc {
    forms: BTreeSet<ComposeVarForm>,
    places: Vec<String>,
    build: bool,
    /// Un defaut non vide existe (jamais renvoye).
    default_set: bool,
    /// Au moins une reference hors de `build.args` ailleurs que sous son
    /// propre nom dans `environment` (valeur composee, label, autre cle…).
    elsewhere: bool,
    /// Au moins une reference hors de `build.args` (Compose la lit).
    outside_args: bool,
    /// Lue par un service qui garde des donnees (base, cache, file de
    /// messages, stockage, recherche).
    infra: bool,
}

/// Service qui garde des donnees : le mot de passe qu'il lit est interne au
/// fichier (genere en « Projet neuf »).
fn holds_data(role: Role) -> bool {
    matches!(
        role,
        Role::Database | Role::Cache | Role::Queue | Role::Storage | Role::Search
    )
}

struct Points {
    list: Vec<ComposePoint>,
    truncated: bool,
}

impl Points {
    fn push(
        &mut self,
        location: String,
        construction: &str,
        action: ComposeAction,
        today: ComposeAction,
        reason: &str,
        alternative: Option<String>,
    ) {
        if self.list.len() == MAX_POINTS {
            self.truncated = true;
            return;
        }
        self.list.push(ComposePoint {
            location: shown(&location),
            construction: construction.to_string(),
            action,
            today: (today != action).then_some(today),
            reason: reason.to_string(),
            alternative,
        });
    }
}

/// Lieu `service.cle` (cle d'une table, ou `CLE=…` d'une liste).
fn env_key(entry: &Value, key: Option<&str>) -> Option<String> {
    match key {
        Some(k) => Some(k.to_string()),
        None => entry
            .as_str()
            .map(|s| s.split_once('=').map_or(s, |(k, _)| k).trim().to_string()),
    }
}

/// Chaines d'une valeur (cle eventuelle de la table ou de la liste
/// `CLE=valeur`).
fn strings<'a>(v: &'a Value, out: &mut Vec<(Option<String>, &'a str)>, key: Option<&str>) {
    match v {
        Value::String(s) => out.push((key.map(str::to_string), s)),
        Value::Array(list) => list.iter().for_each(|e| strings(e, out, key)),
        Value::Object(map) => map.iter().for_each(|(_, e)| strings(e, out, key)),
        _ => {}
    }
}

/// `text` (aux espaces pres) n'est que la reference a `name` : `$NAME`,
/// `${NAME}` ou `${NAME<forme>defaut}` sans autre reference.
fn only_reference(text: &str, name: &str) -> bool {
    let t = text.trim();
    if t.strip_prefix('$') == Some(name) {
        return true;
    }
    let Some(inner) = t.strip_prefix("${").and_then(|i| i.strip_suffix('}')) else {
        return false;
    };
    let Some(rest) = inner.strip_prefix(name) else {
        return false;
    };
    (rest.is_empty() || rest.starts_with([':', '-', '?', '+'])) && !rest.contains(['$', '}'])
}

fn collect_vars(doc: &Value, infra: &HashSet<&str>, vars: &mut BTreeMap<String, VarAcc>) {
    // `own` : cle `environment` qui porte la valeur (sinon `None`) ; `data` :
    // lue par un service qui garde des donnees.
    let mut add = |place: String, text: &str, build: bool, own: Option<&str>, data: bool| {
        for r in refs(text) {
            let acc = vars.entry(r.name.clone()).or_default();
            acc.forms.insert(r.form);
            acc.build |= build;
            acc.infra |= data;
            // `build.args` : resolu par l'agent avec la valeur du projet
            // (composition comprise, C6).
            if !build {
                acc.outside_args = true;
                // Sous son propre nom ET seule dans la valeur : l'agent
                // remplace toute la valeur, rien n'est perdu ; sinon
                // (`prefix-${FOO}`), la composition du fichier disparait.
                acc.elsewhere |= own != Some(r.name.as_str()) || !only_reference(text, &r.name);
            }
            if r.default.as_deref().is_some_and(|d| !d.is_empty()) {
                acc.default_set = true;
            }
            let place = shown(&place);
            if acc.places.len() < MAX_PLACES && !acc.places.contains(&place) {
                acc.places.push(place);
            }
        }
    };
    if let Some(root) = doc.as_object() {
        for (key, value) in root {
            if key == "services" || key.starts_with("x-") {
                continue;
            }
            let mut found = Vec::new();
            match value {
                Value::Object(map) => {
                    for (sub, v) in map {
                        strings(v, &mut found, Some(&format!("{key}.{sub}")));
                    }
                }
                v => strings(v, &mut found, Some(key.as_str())),
            }
            for (place, text) in found {
                add(
                    place.unwrap_or_else(|| key.clone()),
                    text,
                    false,
                    None,
                    false,
                );
            }
        }
    }
    for (name, service) in services_of(doc) {
        let Some(map) = service.as_object() else {
            continue;
        };
        let data = infra.contains(name);
        for (key, value) in map {
            match (key.as_str(), value) {
                ("environment", Value::Object(env)) => {
                    for (k, v) in env {
                        if let Some(s) = v.as_str() {
                            add(format!("{name}.{k}"), s, false, Some(k), data);
                        }
                    }
                }
                ("environment", Value::Array(list)) => {
                    for e in list {
                        if let (Some(k), Some(s)) = (env_key(e, None), e.as_str()) {
                            let value = s.split_once('=').map_or("", |(_, v)| v);
                            add(format!("{name}.{k}"), value, false, Some(k.as_str()), data);
                        }
                    }
                }
                ("build", Value::Object(build)) => {
                    for (bk, bv) in build {
                        match (bk.as_str(), bv) {
                            ("args", args) => {
                                for e in rules::build_arg_entries(args).0 {
                                    let place = format!("{name}.build.args.{}", e.name);
                                    match &e.value {
                                        Some(text) => add(place, text, true, None, data),
                                        // `NOM` seul : la variable du projet de
                                        // meme nom.
                                        None if valid_name(&e.name) => add(
                                            place,
                                            &format!("${{{}}}", e.name),
                                            true,
                                            None,
                                            data,
                                        ),
                                        None => {}
                                    }
                                }
                            }
                            (other, v) => {
                                let mut found = Vec::new();
                                strings(v, &mut found, None);
                                for (_, text) in found {
                                    add(format!("{name}.build.{other}"), text, false, None, data);
                                }
                            }
                        }
                    }
                }
                (other, v) => {
                    let mut found = Vec::new();
                    strings(v, &mut found, None);
                    for (_, text) in found {
                        add(format!("{name}.{other}"), text, false, None, data);
                    }
                }
            }
        }
    }
}

/// Cles `environment` des services : fixees avec une valeur, ou passees sans
/// valeur (`- CLE`, `CLE:` vide, `CLE=`), que l'environnement fournira.
fn environment_keys(doc: &Value) -> (HashSet<String>, HashSet<String>) {
    let (mut valued, mut bare) = (HashSet::new(), HashSet::new());
    for (_, service) in services_of(doc) {
        match service.get("environment") {
            Some(Value::Object(env)) => {
                for (k, v) in env {
                    let empty = match v {
                        Value::Null => true,
                        Value::String(s) => s.is_empty(),
                        _ => false,
                    };
                    (if empty { &mut bare } else { &mut valued }).insert(k.clone());
                }
            }
            Some(Value::Array(list)) => {
                for e in list.iter().filter_map(Value::as_str) {
                    match e.split_once('=') {
                        Some((k, v)) if !v.is_empty() => valued.insert(k.trim().to_string()),
                        Some((k, _)) => bare.insert(k.trim().to_string()),
                        None => bare.insert(e.trim().to_string()),
                    };
                }
            }
            _ => {}
        }
    }
    (valued, bare)
}

/// L'adresse d'une base ou d'un service de donnees (`DATABASE_URL`,
/// `REDIS_URL`…) sera saisie par l'utilisateur : elle contient alors le mot
/// de passe, qu'il doit connaitre (une valeur generee n'est jamais
/// reaffichee). C'est le cas quand le fichier la lit sans defaut
/// (`${X}`, `${X:?}`, `${X:-}`), la passe sans valeur (`- X`, `X:` vide), ou
/// quand `.env.example` la nomme (`env_file`), tant qu'aucun service ne la
/// fixe avec une valeur. Une adresse fixee dans le fichier releve de
/// [`literal_address`].
fn address_to_provide(
    doc: &Value,
    vars: &BTreeMap<String, VarAcc>,
    env_example: &[String],
) -> bool {
    let read = vars.iter().any(|(n, acc)| {
        secret_gen::data_address(n)
            && acc.forms.iter().any(|f| match f {
                ComposeVarForm::RequiredNonEmpty
                | ComposeVarForm::Required
                | ComposeVarForm::Bare => true,
                // Defaut vide (`${X:-}`) : rien ne remplace la saisie.
                ComposeVarForm::Default => !acc.default_set,
                ComposeVarForm::Alternative => false,
            })
    });
    if read {
        return true;
    }
    let (valued, bare) = environment_keys(doc);
    env_example
        .iter()
        .chain(bare.iter())
        .any(|n| secret_gen::data_address(n) && !valued.contains(n))
}

/// Un service recoit une adresse de base ou de service de donnees
/// (`DATABASE_URL`, `REDIS_URL`…) fixee dans le fichier, en valeur ou par un
/// defaut non vide, sans reference a une variable de mot de passe
/// (`postgresql://postgres:postgres@db/app`,
/// `${DATABASE_URL:-postgresql://postgres:postgres@db/app}`) : l'application
/// se connecte avec le mot de passe ecrit dedans, celui du service ne peut
/// donc pas etre tire. Seule une adresse qui reprend `${POSTGRES_PASSWORD}`
/// (ou une autre variable de mot de passe) reste coherente avec un tirage.
fn literal_address(doc: &Value) -> bool {
    // Une adresse lue seulement par variable (`${DATABASE_URL}`) est aussi
    // retenue ici, mais `address_to_provide` passe avant (adresse a saisir).
    let literal = |v: &str| {
        !v.trim().is_empty() && !refs(v).iter().any(|r| secret_gen::password_name(&r.name))
    };
    services_of(doc)
        .into_iter()
        .any(|(_, service)| match service.get("environment") {
            Some(Value::Object(env)) => env
                .iter()
                .any(|(k, v)| secret_gen::data_address(k) && v.as_str().is_some_and(literal)),
            Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).any(|e| {
                e.split_once('=')
                    .is_some_and(|(k, v)| secret_gen::data_address(k.trim()) && literal(v))
            }),
            _ => false,
        })
}

/// Ce que le fichier sait de toutes les variables (classement).
struct ClassCtx<'a> {
    /// Le fichier definit un service qui garde des donnees.
    infra_in_file: bool,
    /// Le fichier lit l'adresse d'une base (`${DATABASE_URL}`, `${REDIS_URL}`…)
    /// : elle sera saisie, avec le mot de passe dedans.
    address_to_provide: bool,
    /// Une adresse de donnees fixee dans le fichier ne reprend aucune
    /// variable de mot de passe.
    literal_address: bool,
    hints: &'a [FileHints],
    /// Port propose pour le service expose (valeur proposee de `PORT`).
    port: Option<u16>,
}

/// Champs de classement d'une variable : classe, format propose et sa
/// source, usage, valeur proposee, famille d'une base.
struct Classified {
    class: ComposeVarClass,
    generate: Option<api_types::projects::GenerateSpec>,
    format_from: Option<String>,
    purpose: Option<String>,
    proposed: Option<String>,
    database: bool,
}

fn classified(name: &str, used_by_infra: bool, ctx: &ClassCtx<'_>) -> Classified {
    let facts = Facts {
        used_by_infra,
        infra_in_file: ctx.infra_in_file,
        address_to_provide: ctx.address_to_provide,
        literal_address: ctx.literal_address,
    };
    let mut out = Classified {
        class: ComposeVarClass::Ordinary,
        generate: None,
        format_from: None,
        purpose: None,
        proposed: None,
        database: secret_gen::database_family(name),
    };
    match secret_gen::classify(name, facts) {
        Class::Generate => {
            out.class = ComposeVarClass::Generate;
            let (spec, from) = env_hints::resolve(name, ctx.hints, secret_gen::default_spec(name));
            out.generate = Some(spec);
            out.format_from = from.map(|p| shown(&p));
        }
        Class::Provide(purpose) => {
            out.class = ComposeVarClass::Provide;
            out.purpose = purpose.map(str::to_string);
        }
        Class::Ordinary(proposed) => {
            out.proposed = match (name, ctx.port) {
                ("PORT", Some(p)) => Some(p.to_string()),
                _ => proposed.map(str::to_string),
            };
        }
    }
    out
}

fn variables(
    vars: BTreeMap<String, VarAcc>,
    env_example: &[String],
    class_ctx: &ClassCtx<'_>,
    notices: &mut Vec<ComposeNotice>,
) -> (Vec<ComposeVariable>, bool) {
    let mut out: Vec<ComposeVariable> = Vec::new();
    let mut secret_defaults = 0;
    for (name, acc) in &vars {
        let need = if acc.forms.iter().any(|f| {
            matches!(
                f,
                ComposeVarForm::RequiredNonEmpty | ComposeVarForm::Required
            )
        }) {
            ComposeVarNeed::Required
        } else if acc.forms.contains(&ComposeVarForm::Bare) {
            ComposeVarNeed::Empty
        } else {
            ComposeVarNeed::Default
        };
        let secret = looks_secret(name);
        if secret && acc.default_set && secret_defaults < MAX_SECRET_DEFAULT_NOTICES {
            secret_defaults += 1;
            notices.push(ComposeNotice {
                service: None,
                message: format!(
                    "{name} a une valeur par défaut dans le fichier (non affichée) : renseignez une vraie valeur."
                ),
            });
        }
        let today = if need == ComposeVarNeed::Required {
            // Exigee par `build.args` seulement : l'agent verifie la valeur et
            // donne un repere a `docker compose config` ; lue aussi ailleurs
            // (ou nom reserve a Compose), Compose echoue sans environnement.
            if !acc.outside_args && rules::config_placeholder_allowed(name) {
                ComposeVarToday::Applied
            } else {
                ComposeVarToday::Fails
            }
        } else if acc.elsewhere {
            ComposeVarToday::NotApplied
        } else {
            ComposeVarToday::Applied
        };
        let c = classified(name, acc.infra, class_ctx);
        out.push(ComposeVariable {
            settable: settable(name),
            name: name.clone(),
            need,
            today,
            forms: acc.forms.iter().copied().collect(),
            // Une valeur generee est toujours un secret.
            secret: secret || c.class == ComposeVarClass::Generate,
            build: acc.build,
            places: acc.places.clone(),
            class: c.class,
            generate: c.generate,
            format_from: c.format_from,
            purpose: c.purpose,
            proposed: c.proposed,
            database: c.database,
        });
    }
    for name in env_example {
        if !vars.contains_key(name) {
            let c = classified(name, false, class_ctx);
            out.push(ComposeVariable {
                settable: settable(name),
                name: name.clone(),
                need: ComposeVarNeed::Suggested,
                today: ComposeVarToday::Applied,
                forms: Vec::new(),
                secret: looks_secret(name) || c.class == ComposeVarClass::Generate,
                build: false,
                places: vec![".env.example".into()],
                class: c.class,
                generate: c.generate,
                format_from: c.format_from,
                purpose: c.purpose,
                proposed: c.proposed,
                database: c.database,
            });
        }
    }
    out.sort_by(|a, b| a.need.cmp(&b.need).then_with(|| a.name.cmp(&b.name)));
    let truncated = out.len() > MAX_VARIABLES;
    out.truncate(MAX_VARIABLES);
    (out, truncated)
}

/// Entree `ports` lue.
#[derive(Debug, PartialEq, Eq)]
struct PortEntry {
    loopback: bool,
    container: u16,
    udp: bool,
}

fn parse_port(entry: &Value) -> Option<PortEntry> {
    match entry {
        Value::Number(n) => Some(PortEntry {
            loopback: false,
            container: n.as_u64().and_then(|n| u16::try_from(n).ok())?,
            udp: false,
        }),
        Value::String(s) => {
            let s = with_defaults(s, 0).unwrap_or_else(|| s.clone());
            let (body, proto) = s.split_once('/').unwrap_or((&s, "tcp"));
            let (host, container) = match body.rsplit_once(':') {
                Some((h, c)) => (h, c),
                None => ("", body),
            };
            let host_ip = if let Some(rest) = host.strip_prefix('[') {
                rest.split_once(']').map_or("", |(ip, _)| ip)
            } else {
                host.rsplit_once(':').map_or("", |(ip, _)| ip)
            };
            let container = container.split('-').next()?.trim().parse::<u16>().ok()?;
            Some(PortEntry {
                loopback: is_loopback(host_ip),
                container,
                udp: proto.eq_ignore_ascii_case("udp"),
            })
        }
        Value::Object(long) => {
            let container = match long.get("target")? {
                Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok())?,
                Value::String(s) => s.trim().parse().ok()?,
                _ => return None,
            };
            Some(PortEntry {
                loopback: long
                    .get("host_ip")
                    .and_then(Value::as_str)
                    .is_some_and(is_loopback),
                container,
                udp: long
                    .get("protocol")
                    .and_then(Value::as_str)
                    .is_some_and(|p| p.eq_ignore_ascii_case("udp")),
            })
        }
        _ => None,
    }
    .filter(|p| p.container != 0)
}

fn is_loopback(ip: &str) -> bool {
    let ip = ip.trim();
    ip == "::1" || ip == "localhost" || ip.starts_with("127.")
}

/// Labels d'un service : (cle, valeur) apres interpolation des defauts de la
/// forme liste.
fn labels(service: &Value) -> Vec<(String, String)> {
    match service.get("labels") {
        Some(Value::Object(map)) => map
            .iter()
            .map(|(k, v)| {
                let v = match v {
                    Value::String(s) => with_defaults(s, 0).unwrap_or_default(),
                    other => other.to_string(),
                };
                (k.clone(), v)
            })
            .collect(),
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(Value::as_str)
            .map(|s| {
                let s = with_defaults(s, 0).unwrap_or_else(|| s.to_string());
                match s.split_once('=') {
                    Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
                    None => (s.trim().to_string(), String::new()),
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `traefik.enable` du service (`None` : absent).
fn traefik_enabled(labels: &[(String, String)]) -> Option<bool> {
    labels
        .iter()
        .find(|(k, _)| k == "traefik.enable")
        .map(|(_, v)| v.eq_ignore_ascii_case("true"))
}

fn traefik_port(labels: &[(String, String)]) -> Option<u16> {
    labels.iter().find_map(|(k, v)| {
        (k.starts_with("traefik.http.services.") && k.ends_with(".loadbalancer.server.port"))
            .then(|| v.trim().parse::<u16>().ok())
            .flatten()
            .filter(|p| *p != 0)
    })
}

/// Domaine d'une regle `Host(`x`)` : ni `localhost`, ni hote invalide.
fn traefik_domain(labels: &[(String, String)]) -> Option<String> {
    labels.iter().find_map(|(k, v)| {
        if !(k.starts_with("traefik.http.routers.") && k.ends_with(".rule")) {
            return None;
        }
        let rest = v.split_once("Host(")?.1;
        let host = rest.trim_start().strip_prefix('`')?.split('`').next()?;
        let host = host.trim().to_ascii_lowercase();
        if host.contains('$') || host == "localhost" || host.ends_with(".localhost") {
            return None;
        }
        crate::domain::domains::normalize_host(&host).ok()
    })
}

/// Texte du healthcheck (`test`), en minuscules.
fn healthcheck_text(service: &Value) -> Option<String> {
    let hc = service.get("healthcheck")?.as_object()?;
    if hc.get("disable").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let text = match hc.get("test")? {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    Some(with_defaults(&text, 0).unwrap_or(text).to_ascii_lowercase())
}

/// Port d'une URL locale du healthcheck (`http://127.0.0.1:3000/…`, 80 ou
/// 443 sans port).
fn healthcheck_port(service: &Value) -> Option<u16> {
    let text = healthcheck_text(service)?;
    for (scheme, default) in [("http://", 80u16), ("https://", 443u16)] {
        let mut search = text.as_str();
        while let Some(pos) = search.find(scheme) {
            let after = &search[pos + scheme.len()..];
            let authority: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '[' | ']'))
                .collect();
            let (host, port) = match authority.rsplit_once(':') {
                Some((h, p)) if !h.ends_with(':') && !p.contains(']') => (h, p.parse::<u16>().ok()),
                _ => (authority.as_str(), Some(default)),
            };
            if matches!(
                host,
                "127.0.0.1" | "localhost" | "0.0.0.0" | "[::1]" | "::1"
            ) && let Some(p) = port.filter(|p| *p != 0)
            {
                return Some(p);
            }
            search = after;
        }
    }
    None
}

/// Port de la variable `PORT` du service (litteral ou defaut).
fn env_port(service: &Value) -> Option<u16> {
    let raw = match service.get("environment")? {
        Value::Object(map) => match map.get("PORT")? {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        },
        Value::Array(list) => list.iter().find_map(|e| {
            let (k, v) = e.as_str()?.split_once('=')?;
            (k.trim() == "PORT").then(|| v.to_string())
        })?,
        _ => return None,
    };
    with_defaults(raw.trim(), 0)?
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
}

fn expose_ports(service: &Value) -> Vec<u16> {
    service
        .get("expose")
        .and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .filter_map(parse_port)
                .map(|p| p.container)
                .collect()
        })
        .unwrap_or_default()
}

fn is_http(port: u16) -> bool {
    HTTP_PORTS.contains(&port) || port == 443
}

/// Classe d'une entree `ports` (B2).
enum PortClass {
    Loopback,
    Infra,
    Http,
    Raw,
}

fn port_class(p: &PortEntry, infra: bool, web_ports: &[u16]) -> PortClass {
    if p.loopback {
        PortClass::Loopback
    } else if infra || INFRA_PORTS.contains(&p.container) {
        PortClass::Infra
    } else if !p.udp && (is_http(p.container) || web_ports.contains(&p.container)) {
        PortClass::Http
    } else {
        PortClass::Raw
    }
}

/// Constats d'une regle de valeur partagee avec l'agent
/// (`shared::compose_rules`) : refuses aujourd'hui comme demain, avec la
/// phrase de l'agent.
fn rule_points(location: &str, construction: &str, findings: Vec<Finding>, points: &mut Points) {
    for (suffix, reason) in findings {
        points.push(
            format!("{location}{suffix}"),
            construction,
            ComposeAction::Refused,
            ComposeAction::Refused,
            &format!("Refusé par Ciphera : {}.", shown(&reason)),
            None,
        );
    }
}

fn normalize_cap(cap: &str) -> String {
    let cap = cap.trim().to_ascii_uppercase();
    cap.strip_prefix("CAP_").unwrap_or(&cap).to_string()
}

fn dev_tool(image: &str) -> Option<&'static str> {
    let image = image.to_ascii_lowercase();
    let image = image.split(['@', ':']).next().unwrap_or("");
    let last = image.rsplit('/').next().unwrap_or(image);
    DEV_TOOLS
        .iter()
        .find(|(p, _)| last.starts_with(p) || image.starts_with(p))
        .map(|(_, what)| *what)
}

/// Point de chaque cle refusee, d'option de build et de securite.
#[allow(clippy::too_many_lines)]
fn service_points(
    name: &str,
    s: &Value,
    role: Role,
    compose_dir: &str,
    web_ports: &[u16],
    services: &HashSet<&str>,
    points: &mut Points,
) -> bool {
    use ComposeAction::*;
    let mut raw_port = false;
    let Some(map) = s.as_object() else {
        return false;
    };
    // Cles que l'agent ne connait pas : refusees telles quelles.
    for key in map.keys() {
        if key.starts_with("x-")
            || SERVICE_KEYS.contains(&key.as_str())
            || SERVICE_DENIED.iter().any(|(k, _)| k == key)
        {
            continue;
        }
        points.push(
            format!("{name}.{key}"),
            "clé inconnue",
            Refused,
            Refused,
            "Clé que Ciphera ne prend pas en charge : le fichier est refusé tant qu'elle reste.",
            Some("Retirez-la.".into()),
        );
    }
    if let Some(image) = map.get("image").and_then(Value::as_str)
        && shared::validate::image(image).is_err()
    {
        if image.contains('$') {
            points.push(
                format!("{name}.image"),
                "image avec variable",
                Kept,
                Refused,
                "Nom d'image composé d'une variable. Aujourd'hui, Ciphera vérifie le fichier avant d'y remplacer les variables et refuse ce nom.",
                Some("Écrivez le nom complet de l'image (registre/dépôt:étiquette).".into()),
            );
        } else {
            points.push(
                format!("{name}.image"),
                "image",
                Refused,
                Refused,
                "Nom d'image invalide ou réservé à Ciphera.",
                Some("Utilisez registre/dépôt:étiquette, ou une section build.".into()),
            );
        }
    }
    if map.get("image").is_some_and(|i| !i.is_string()) {
        points.push(
            format!("{name}.image"),
            "image",
            Refused,
            Refused,
            "Nom d'image attendu en texte.",
            Some("Utilisez registre/dépôt:étiquette.".into()),
        );
    }
    if map.get("container_name").is_some_and(|v| !is_empty(v)) {
        points.push(
            format!("{name}.container_name"),
            "container_name",
            Removed,
            Refused,
            "Ciphera nomme les conteneurs ; l'ancien nom reste joignable comme alias réseau s'il est valide.",
            Some(format!("Joignez ce service par son nom ({name}).")),
        );
    }
    let all_labels = labels(s);
    if all_labels
        .iter()
        .any(|(k, _)| FOREIGN_LABELS.iter().any(|p| k.starts_with(p)))
    {
        points.push(
            format!("{name}.labels"),
            "labels traefik.* / dokploy / coolify / caddy / watchtower",
            Removed,
            Kept,
            "Lus pour proposer le service, le port et le domaine, puis retirés : un Traefik ou un Watchtower posé un jour sur le serveur les suivrait.",
            Some("Les domaines se règlent dans Ciphera (onglet Domaines).".into()),
        );
    }
    if all_labels
        .iter()
        .any(|(k, _)| k.starts_with("dev.ciphera."))
    {
        points.push(
            format!("{name}.labels"),
            "labels dev.ciphera.*",
            Refused,
            Refused,
            "Préfixe réservé aux étiquettes posées par Ciphera.",
            Some("Renommez ces étiquettes.".into()),
        );
    }
    if let Some(list) = map.get("ports").and_then(Value::as_array) {
        for (i, entry) in list.iter().enumerate() {
            let location = format!("{name}.ports[{i}]");
            let Some(p) = parse_port(entry) else {
                points.push(
                    location,
                    "ports",
                    Refused,
                    Refused,
                    "Entrée de port illisible.",
                    Some("Utilisez expose avec le port du conteneur.".into()),
                );
                continue;
            };
            let c = p.container;
            match port_class(&p, role.is_infra(), web_ports) {
                PortClass::Loopback => points.push(
                    location,
                    "ports (boucle locale)",
                    Converted,
                    Refused,
                    "Publication sur la boucle locale du serveur, sans effet sous Ciphera : retirée, le port est ajouté à expose.",
                    Some(format!("Remplacez par expose: [\"{c}\"].")),
                ),
                PortClass::Infra => points.push(
                    location,
                    "ports (infrastructure)",
                    Removed,
                    Refused,
                    "Service d'infrastructure : jamais publié sur Internet, joignable seulement par les services du projet.",
                    Some("Retirez cette ligne.".into()),
                ),
                PortClass::Http => points.push(
                    location,
                    "ports (HTTP)",
                    Converted,
                    Refused,
                    "Le proxy de Ciphera publie le HTTP(S) avec TLS : la publication directe est retirée, le port est ajouté à expose et proposé au domaine.",
                    Some(format!("Remplacez par expose: [\"{c}\"].")),
                ),
                PortClass::Raw => {
                    raw_port = true;
                    let proto = if p.udp { "UDP" } else { "TCP" };
                    points.push(
                        location,
                        "ports (TCP/UDP brut)",
                        Unsupported,
                        Refused,
                        "Pas encore pris en charge : publier un port brut sur le serveur demande une décision (qui confirme, quelle plage). Aujourd'hui, le fichier est refusé tant que cette ligne reste ; plus tard, Ciphera la retirera avec un avertissement.",
                        Some(format!(
                            "Le port {c}/{proto} ne sera pas joignable depuis l'extérieur."
                        )),
                    );
                }
            }
        }
    }
    match map.get("build") {
        Some(Value::String(ctx)) if join(compose_dir, ctx).is_none() => points.push(
            format!("{name}.build"),
            "build.context",
            Refused,
            Refused,
            "Contexte de build hors du dépôt (chemin absolu, URL ou ..).",
            Some("Utilisez un dossier du dépôt.".into()),
        ),
        Some(Value::Object(build)) => {
            for (key, value) in build {
                match key.as_str() {
                    "context" => {
                        if value.as_str().and_then(|c| join(compose_dir, c)).is_none() {
                            points.push(
                                format!("{name}.build.context"),
                                "build.context",
                                Refused,
                                Refused,
                                "Contexte de build hors du dépôt (chemin absolu, URL ou ..).",
                                Some("Utilisez un dossier du dépôt.".into()),
                            );
                        }
                    }
                    "args" => build_arg_points(name, value, points),
                    k if BUILD_KEYS.contains(&k) => {
                        if !value.is_string() {
                            points.push(
                                format!("{name}.build.{k}"),
                                "build",
                                Refused,
                                Refused,
                                "Texte attendu.",
                                None,
                            );
                        }
                    }
                    // Refusee par l'agent seulement si elle a une valeur.
                    k if BUILD_DENIED.iter().any(|(d, _)| *d == k) && is_empty(value) => {}
                    k => points.push(
                        format!("{name}.build.{k}"),
                        "build",
                        Refused,
                        Refused,
                        "Option de build non prise en charge (accès au réseau, à l'hôte ou à des secrets du serveur).",
                        Some("Gardez context, dockerfile et target.".into()),
                    ),
                }
            }
        }
        _ => {}
    }
    if map.get("build").is_some_and(|b| !b.is_null()) && map.contains_key("image") {
        points.push(
            format!("{name}.image"),
            "image + build",
            Converted,
            Converted,
            "L'image construite depuis le dépôt est utilisée ; image est ignorée.",
            None,
        );
    }
    if let Some(list) = map.get("volumes").and_then(Value::as_array) {
        for (i, v) in list.iter().enumerate() {
            volume_point(name, i, v, compose_dir, points);
        }
    }
    if let Some(Value::Object(nets)) = map.get("networks") {
        let mut count = 0;
        for (net, def) in nets {
            match def {
                Value::Null => continue,
                Value::Object(cfg) => {
                    for k in cfg.keys() {
                        if k != "aliases" && !IGNORED_NETWORK_KEYS.contains(&k.as_str()) {
                            points.push(
                                format!("{name}.networks.{net}.{k}"),
                                "réseau du service",
                                Refused,
                                Refused,
                                "Réglage de réseau que Ciphera ne prend pas en charge : chaque service est placé sur le réseau du projet.",
                                Some("Retirez-le ; gardez seulement aliases.".into()),
                            );
                        }
                    }
                }
                _ => {
                    points.push(
                        format!("{name}.networks.{net}"),
                        "réseau du service",
                        Refused,
                        Refused,
                        "Table attendue.",
                        None,
                    );
                    continue;
                }
            }
            let Some(aliases) = def.get("aliases").and_then(Value::as_array) else {
                continue;
            };
            count += aliases.len();
            for (i, alias) in aliases.iter().enumerate() {
                if alias.as_str().is_some_and(|a| services.contains(a)) {
                    points.push(
                        format!("{name}.networks.{net}.aliases[{i}]"),
                        "alias réseau",
                        Refused,
                        Refused,
                        "Alias égal au nom d'un service du fichier (ce service compris) : les noms se confondraient.",
                        Some("Choisissez un autre alias.".into()),
                    );
                } else if !alias.as_str().is_some_and(valid_alias) {
                    points.push(
                        format!("{name}.networks.{net}.aliases[{i}]"),
                        "alias réseau",
                        Refused,
                        Refused,
                        "Alias réservé ou invalide : ni ciphera-*, ni *.internal ; lettres minuscules, chiffres, « . » et « - », 63 au plus.",
                        Some(format!(
                            "Joignez ce service par son nom ({name}) ou choisissez un alias sans préfixe ciphera-."
                        )),
                    );
                }
            }
        }
        if count > MAX_ALIASES {
            points.push(
                format!("{name}.networks"),
                "alias réseau",
                Refused,
                Refused,
                &format!("Plus de {MAX_ALIASES} alias pour ce service."),
                Some("Retirez des alias.".into()),
            );
        }
    }
    if let Some(list) = map.get("cap_add").and_then(Value::as_array) {
        for (i, cap) in list.iter().enumerate() {
            let Some(raw) = cap.as_str() else { continue };
            let cap = normalize_cap(raw);
            if ALLOWED_CAPS.contains(&cap.as_str()) {
                continue;
            }
            let location = format!("{name}.cap_add[{i}]");
            if cap == "DAC_READ_SEARCH" {
                points.push(
                    location,
                    "cap_add DAC_READ_SEARCH",
                    Removed,
                    Refused,
                    "Inutile sous Ciphera : les fichiers du dépôt montés sont des copies lisibles (0644/0755).",
                    Some("Retirez cette capacité.".into()),
                );
            } else {
                points.push(
                    location,
                    "cap_add",
                    Refused,
                    Refused,
                    "Capacité qui donne trop de pouvoir sur le serveur.",
                    Some(format!("Capacités permises : {}.", ALLOWED_CAPS.join(", "))),
                );
            }
        }
    }
    if let Some(list) = map.get("security_opt").and_then(Value::as_array) {
        for (i, opt) in list.iter().enumerate() {
            let ok = opt.as_str().is_some_and(|o| SECURITY_OPTS.contains(&o));
            if !ok {
                points.push(
                    format!("{name}.security_opt[{i}]"),
                    "security_opt",
                    Refused,
                    Refused,
                    "Seul no-new-privileges est permis : les autres options affaiblissent l'isolation.",
                    Some("Retirez cette option.".into()),
                );
            }
        }
    }
    for (key, check) in [
        ("logging", rules::logging as fn(&Value) -> Vec<Finding>),
        ("ulimits", rules::ulimits),
        ("deploy", rules::deploy),
    ] {
        if let Some(v) = map.get(key) {
            rule_points(&format!("{name}.{key}"), key, check(v), points);
        }
    }
    if let Some(reason) = map.get("scale").and_then(rules::replicas) {
        rule_points(
            &format!("{name}.scale"),
            "scale",
            vec![(String::new(), reason.into())],
            points,
        );
    }
    for (key, reason, alternative) in REFUSED_KEYS {
        if map.get(*key).is_some_and(|v| !is_empty(v)) {
            points.push(
                format!("{name}.{key}"),
                key,
                Refused,
                Refused,
                reason,
                Some((*alternative).to_string()),
            );
        }
    }
    if map.get("extends").is_some_and(|e| e.get("file").is_some()) {
        points.push(
            format!("{name}.extends"),
            "extends.file",
            Refused,
            Refused,
            "Un seul fichier est lu.",
            Some("Recopiez le service étendu dans ce fichier.".into()),
        );
    }
    if let Some(Value::Object(deps)) = map.get("depends_on") {
        let waits = deps.values().any(|d| {
            matches!(
                d.get("condition").and_then(Value::as_str),
                Some("service_healthy" | "service_completed_successfully")
            )
        });
        if waits {
            points.push(
                format!("{name}.depends_on"),
                "depends_on (condition)",
                Converted,
                Kept,
                "Ciphera attendra la santé ou la fin des services dont il dépend (aujourd'hui, l'ordre de démarrage seul est suivi).",
                None,
            );
        }
    }
    raw_port
}

/// Arguments acceptes de `build.args` (refus de la regle partagee avec
/// l'agent ecartes) ; aucun si la section entiere est refusee (trop
/// d'arguments, trop volumineuse).
fn accepted_build_args(args: &Value) -> Vec<BuildArgEntry> {
    let findings = rules::build_args(args, true);
    if findings.iter().any(|(suffix, _)| suffix.is_empty()) {
        return Vec::new();
    }
    let refused: HashSet<&str> = findings.iter().map(|(s, _)| s.as_str()).collect();
    rules::build_arg_entries(args)
        .0
        .into_iter()
        .filter(|e| !refused.contains(e.suffix.as_str()))
        .collect()
}

/// Argument tel que l'assistant l'annonce (jamais sa valeur ni son defaut).
fn build_arg_info(service: &str, e: &BuildArgEntry) -> ComposeBuildArg {
    let (source, variables, has_default, required) = match &e.value {
        None => (
            ComposeBuildArgSource::Variable,
            vec![e.name.clone()],
            false,
            false,
        ),
        // Syntaxe deja verifiee (`accepted_build_args`).
        Some(text) => match Template::parse(text) {
            Err(_) => (ComposeBuildArgSource::Literal, Vec::new(), false, false),
            Ok(t) => {
                let refs = t.refs();
                let mut variables: Vec<String> = Vec::new();
                for r in &refs {
                    if !variables.contains(&r.name) {
                        variables.push(r.name.clone());
                    }
                }
                let source = if t.is_literal() {
                    ComposeBuildArgSource::Literal
                } else if t.is_single_reference() {
                    ComposeBuildArgSource::Variable
                } else {
                    ComposeBuildArgSource::Composed
                };
                (
                    source,
                    variables,
                    refs.iter().any(|r| {
                        matches!(
                            r.op,
                            TemplateOp::DefaultIfEmpty | TemplateOp::DefaultIfUnset
                        )
                    }),
                    refs.iter().any(|r| r.op.is_required()),
                )
            }
        },
    };
    let secret = looks_secret(&e.name) || variables.iter().any(|v| looks_secret(v));
    ComposeBuildArg {
        service: shown(service),
        name: e.name.clone(),
        source,
        variables,
        has_default,
        required,
        secret,
    }
}

/// `build.args` (C6) : refus de la regle partagee avec l'agent (memes
/// emplacements) ; argument accepte garde (a confirmer s'il ressemble a un
/// secret).
fn build_arg_points(name: &str, args: &Value, points: &mut Points) {
    use ComposeAction::*;
    rule_points(
        &format!("{name}.build.args"),
        "build.args",
        rules::build_args(args, true),
        points,
    );
    for e in accepted_build_args(args) {
        let location = format!("{name}.build.args.{}", e.name);
        if build_arg_info(name, &e).secret {
            points.push(
                location,
                "build.args (secret)",
                Confirm,
                Confirm,
                "Passé au build. Si sa valeur vient d'une variable secrète, elle restera lisible dans l'historique de l'image : le déploiement est refusé tant que la case « Figer cette valeur secrète dans l'image » n'est pas cochée pour cet argument et la variable secrète dont il vient.",
                Some("Passez plutôt ce secret en variable d'exécution (ou, plus tard, RUN --mount=type=secret).".into()),
            );
        } else {
            points.push(
                location,
                "build.args",
                Kept,
                Kept,
                "Passé au build : valeur de la variable du projet, sinon défaut du fichier.",
                None,
            );
        }
    }
}

/// Arguments de build de chaque service, pour l'assistant ; vrai si la
/// liste a atteint sa borne.
fn build_arg_list(doc: &Value) -> (Vec<ComposeBuildArg>, bool) {
    let mut out = Vec::new();
    for (name, s) in services_of(doc) {
        let Some(args) = s
            .get("build")
            .and_then(Value::as_object)
            .and_then(|b| b.get("args"))
        else {
            continue;
        };
        for e in accepted_build_args(args) {
            if out.len() == MAX_BUILD_ARG_LIST {
                return (out, true);
            }
            out.push(build_arg_info(name, &e));
        }
    }
    (out, false)
}

fn volume_point(name: &str, i: usize, v: &Value, compose_dir: &str, points: &mut Points) {
    use ComposeAction::*;
    let location = format!("{name}.volumes[{i}]");
    let (source, read_only) = match v {
        Value::String(s) => {
            let parts: Vec<&str> = s.split(':').collect();
            if parts.len() < 2 {
                return;
            }
            if parts[0].starts_with('.') && rules::short_mount_invalid(&parts) {
                points.push(
                    location,
                    "montage invalide",
                    Refused,
                    Refused,
                    "Montage du dépôt mal écrit (cible relative ou options en trop).",
                    Some("Écrivez ./chemin:/cible:ro.".into()),
                );
                return;
            }
            let opts: Vec<&str> = parts
                .get(2)
                .map(|m| m.split(',').collect())
                .unwrap_or_default();
            if parts[0].starts_with('.')
                && let Some(bad) = opts.iter().find(|o| !MOUNT_OPTIONS.contains(*o))
            {
                points.push(
                    location,
                    "option de montage",
                    Refused,
                    Refused,
                    &format!(
                        "Option de montage {} refusée : seule la lecture seule (:ro) est permise.",
                        shown(bad)
                    ),
                    Some("Gardez seulement :ro.".into()),
                );
                return;
            }
            (parts[0].to_string(), !opts.is_empty())
        }
        Value::Object(long) => {
            rule_points(&location, "montage", rules::long_mount_keys(long), points);
            match long.get("type").and_then(Value::as_str) {
                Some("bind") => {}
                Some("volume" | "tmpfs") => return,
                Some(_) => {
                    points.push(
                        format!("{location}.type"),
                        "montage",
                        Refused,
                        Refused,
                        "Type de montage refusé : volume, tmpfs ou bind (chemin du dépôt en lecture seule).",
                        None,
                    );
                    return;
                }
                None => {
                    points.push(
                        location,
                        "montage",
                        Refused,
                        Refused,
                        "Montage sans type : chemin du serveur refusé.",
                        Some("Montez un fichier du dépôt (./x:/y:ro) ou un volume nommé.".into()),
                    );
                    return;
                }
            }
            (
                long.get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                long.get("read_only").and_then(Value::as_bool) == Some(true),
            )
        }
        _ => return,
    };
    let host_path = source.starts_with('/') || source.starts_with('~');
    let relative = source.starts_with('.');
    if host_path {
        let socket = source.contains("docker.sock");
        points.push(
            location,
            if socket {
                "socket Docker"
            } else {
                "montage de l'hôte"
            },
            Refused,
            Refused,
            if socket {
                "Le socket Docker donne le contrôle du serveur entier."
            } else {
                "Monte un chemin du serveur dans le conteneur."
            },
            Some("Montez un fichier du dépôt (./x:/y:ro) ou un volume nommé.".into()),
        );
    } else if relative {
        if join(compose_dir, &source).is_none() {
            points.push(
                location,
                "montage hors du dépôt",
                Refused,
                Refused,
                "Le chemin sort du dépôt.",
                Some("Montez un fichier du dépôt.".into()),
            );
        } else if read_only {
            points.push(
                location,
                "montage du dépôt (lecture seule)",
                Kept,
                Kept,
                "Copié depuis le dépôt (0644/0755, bit d'exécution retiré : lancez un script par sh).",
                None,
            );
        } else {
            points.push(
                location,
                "montage du dépôt en écriture",
                Confirm,
                Refused,
                "Écrire dans le dépôt cloné n'a pas de sens (supprimé après le build) : à confirmer, conversion en volume nommé (contenu initial perdu).",
                Some("Ajoutez :ro si le conteneur ne fait que lire.".into()),
            );
        }
    }
}

fn root_points(doc: &Value, points: &mut Points) {
    use ComposeAction::*;
    if doc.get("name").is_some() {
        points.push(
            "name".into(),
            "name",
            Removed,
            Removed,
            "Ignoré : Ciphera nomme le projet (aucun partage entre projets).",
            None,
        );
    }
    if let Some(nets) = doc.get("networks").and_then(Value::as_object) {
        for (net, def) in nets {
            let custom = def.as_object().is_some_and(|d| {
                [
                    "external",
                    "name",
                    "driver",
                    "driver_opts",
                    "ipam",
                    "internal",
                ]
                .iter()
                .any(|k| d.contains_key(*k))
            });
            if custom {
                points.push(
                    format!("networks.{net}"),
                    "networks",
                    Removed,
                    Removed,
                    "Remplacé par le réseau privé du projet : rejoindre un réseau externe (dokploy-network, traefik…) contournerait l'isolement et le filtrage.",
                    None,
                );
            }
        }
    }
    if let Some(vols) = doc.get("volumes").and_then(Value::as_object) {
        for (vol, def) in vols {
            let Some(d) = def.as_object() else { continue };
            if ["external", "driver", "driver_opts"]
                .iter()
                .any(|k| d.contains_key(*k))
            {
                points.push(
                    format!("volumes.{vol}"),
                    "volumes (externe ou pilote)",
                    Refused,
                    Refused,
                    "Un volume externe ou un pilote peut viser un chemin du serveur.",
                    Some("Déclarez un volume nommé simple.".into()),
                );
            } else if d.contains_key("name") {
                points.push(
                    format!("volumes.{vol}.name"),
                    "volumes.name",
                    Removed,
                    Removed,
                    "Ignoré : les volumes sont propres au projet.",
                    None,
                );
            }
        }
    }
    for (key, reason, alt) in [
        (
            "include",
            "Un seul fichier est lu.",
            "Recopiez les services inclus dans ce fichier.",
        ),
        (
            "secrets",
            "Lit un fichier du serveur.",
            "Utilisez des variables secrètes du projet.",
        ),
        (
            "configs",
            "Lit un fichier du serveur.",
            "Montez un fichier du dépôt en lecture seule.",
        ),
    ] {
        if doc.get(key).is_some() {
            points.push(key.into(), key, Refused, Refused, reason, Some(alt.into()));
        }
    }
    if let Some(root) = doc.as_object() {
        for key in root.keys() {
            if key.starts_with("x-")
                || ROOT_KEYS.contains(&key.as_str())
                || matches!(key.as_str(), "include" | "secrets" | "configs")
            {
                continue;
            }
            points.push(
                key.clone(),
                "clé inconnue",
                Refused,
                Refused,
                "Clé de premier niveau que Ciphera ne prend pas en charge : le fichier est refusé tant qu'elle reste.",
                Some("Retirez-la.".into()),
            );
        }
    }
}

/// `env_file` des services, par chemin ([`MAX_ENV_FILES`] chemins et
/// [`MAX_ENV_FILE_SERVICES`] services par chemin au plus ; `truncated` sinon).
fn env_files(
    doc: &Value,
    compose_dir: &str,
    tree: Option<&HashSet<String>>,
    points: &mut Points,
    truncated: &mut bool,
) -> Vec<ComposeEnvFile> {
    let mut found: BTreeMap<String, ComposeEnvFile> = BTreeMap::new();
    for (name, s) in services_of(doc) {
        let entries: Vec<(&str, bool)> = match s.get("env_file") {
            Some(Value::String(p)) => vec![(p.as_str(), true)],
            Some(Value::Array(list)) => list
                .iter()
                .filter_map(|e| match e {
                    Value::String(p) => Some((p.as_str(), true)),
                    Value::Object(o) => Some((
                        o.get("path").and_then(Value::as_str)?,
                        o.get("required").and_then(Value::as_bool).unwrap_or(true),
                    )),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        for (raw, required) in entries {
            let Some(path) = join(compose_dir, raw).filter(|p| shared::validate::path(p).is_ok())
            else {
                points.push(
                    format!("{name}.env_file"),
                    "env_file",
                    ComposeAction::Refused,
                    ComposeAction::Refused,
                    "Fichier hors du dépôt.",
                    Some("Utilisez les variables du projet.".into()),
                );
                continue;
            };
            if !found.contains_key(&path) && found.len() >= MAX_ENV_FILES {
                *truncated = true;
                continue;
            }
            let entry = found.entry(path.clone()).or_insert_with(|| ComposeEnvFile {
                present: tree.map(|t| t.contains(&path)),
                path,
                required: false,
                services: Vec::new(),
            });
            entry.required |= required;
            if !entry.services.iter().any(|n| n == name) {
                if entry.services.len() < MAX_ENV_FILE_SERVICES {
                    entry.services.push(name.to_string());
                } else {
                    *truncated = true;
                }
            }
        }
    }
    let files: Vec<ComposeEnvFile> = found.into_values().collect();
    for f in &files {
        if f.required && f.present == Some(false) {
            points.push(
                format!("env_file {}", f.path),
                "env_file",
                ComposeAction::Refused,
                ComposeAction::Refused,
                "Fichier obligatoire absent du dépôt : le déploiement échouera.",
                Some("Ajoutez required: false et renseignez les variables ci-dessous.".into()),
            );
        }
    }
    files
}

fn build_targets(
    doc: &Value,
    compose_dir: &str,
    ctx: &Context,
    points: &mut Points,
    truncated: &mut bool,
) -> Vec<ComposeBuildTarget> {
    let mut out = Vec::new();
    for (name, s) in services_of(doc) {
        let Some(build) = s.get("build").and_then(Value::as_object) else {
            continue;
        };
        let Some(target) = build.get("target").and_then(Value::as_str) else {
            continue;
        };
        if out.len() >= MAX_BUILD_TARGETS {
            *truncated = true;
            break;
        }
        let dockerfile = s
            .get("build")
            .and_then(|b| dockerfile_of(compose_dir, b))
            .unwrap_or_default();
        let read = ctx.dockerfiles.get(&dockerfile).and_then(|c| c.as_deref());
        let stages = read.map(dockerfile_stages).unwrap_or_default();
        let names: Vec<String> = stages
            .iter()
            .filter_map(|s| s.name.clone())
            .take(16)
            .collect();
        let wanted = target.to_ascii_lowercase();
        let found = read.map(|_| names.contains(&wanted));
        if found == Some(false) {
            points.push(
                format!("{name}.build.target"),
                "build.target",
                ComposeAction::Refused,
                ComposeAction::Refused,
                "Étage absent du Dockerfile : le build échouera.",
                Some(if names.is_empty() {
                    "Le Dockerfile n'a aucun étage nommé (FROM … AS nom).".to_string()
                } else {
                    format!("Étages du Dockerfile : {}.", names.join(", "))
                }),
            );
        }
        out.push(ComposeBuildTarget {
            service: name.to_string(),
            target: shown(target),
            dockerfile: shown(&dockerfile),
            found,
            stages: names,
        });
    }
    out
}

/// Ports `EXPOSE` de l'etage construit (cible, sinon dernier).
fn dockerfile_expose(s: &Value, compose_dir: &str, ctx: &Context) -> Vec<u16> {
    let Some(build) = s.get("build") else {
        return Vec::new();
    };
    let Some(path) = dockerfile_of(compose_dir, build) else {
        return Vec::new();
    };
    let Some(text) = ctx.dockerfiles.get(&path).and_then(|c| c.as_deref()) else {
        return Vec::new();
    };
    let stages = dockerfile_stages(text);
    let target = build
        .get("target")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    let stage = match target {
        Some(t) => stages
            .iter()
            .find(|s| s.name.as_deref() == Some(t.as_str())),
        None => stages.last(),
    };
    stage.map(|s| s.exposed.clone()).unwrap_or_default()
}

struct Candidate {
    info: ComposeCandidate,
    traefik: bool,
    score: i32,
}

/// Analyse et sa taille serialisee ; `None` au-dela de
/// [`MAX_ANALYSIS_BYTES`] (ni renvoyee ni gardee en cache).
pub fn sized(analysis: ComposeAnalysis) -> Option<(ComposeAnalysis, usize)> {
    let bytes = serde_json::to_vec(&analysis).ok()?.len();
    (bytes <= MAX_ANALYSIS_BYTES).then_some((analysis, bytes))
}

/// Lit un fichier Compose (contenu non fiable) et l'analyse.
pub fn analyze_text(
    text: &str,
    compose_path: &str,
    ctx: &Context,
) -> Result<ComposeAnalysis, ParseError> {
    let doc = detect::parse(text)?;
    analyze(&doc, compose_path, ctx)
}

/// Analyse d'un document deja lu par `detect::parse`.
pub fn analyze(
    doc: &Value,
    compose_path: &str,
    ctx: &Context,
) -> Result<ComposeAnalysis, ParseError> {
    let detected = detect::analyze(doc)?;
    let by_name: HashMap<&str, &detect::Service> =
        detected.iter().map(|s| (s.name.as_str(), s)).collect();
    let compose_dir = dir_of(compose_path);
    let mut points = Points {
        list: Vec::new(),
        truncated: false,
    };
    let mut notices: Vec<ComposeNotice> = Vec::new();
    let mut truncated = false;
    let service_names: HashSet<&str> = services_of(doc).into_iter().map(|(n, _)| n).collect();

    root_points(doc, &mut points);
    let mut candidates: Vec<Candidate> = Vec::new();
    for (name, s) in services_of(doc) {
        let Some(info) = by_name.get(name) else {
            continue;
        };
        if !rules::valid_service_name(name) {
            // D18 : Compose donne a chaque service son nom comme alias sur
            // ses reseaux, reseau d'une base compris.
            points.push(
                name.to_string(),
                "nom de service",
                ComposeAction::Refused,
                ComposeAction::Refused,
                "Nom de service avec un point : refusé, il pourrait prendre l'adresse réservée à une base de données (<nom>.db.internal).",
                Some("Renommez le service sans point (par exemple api-internal).".into()),
            );
        }
        let lbl = labels(s);
        let enabled = traefik_enabled(&lbl);
        let t_port = traefik_port(&lbl);
        let hc_port = healthcheck_port(s);
        let web_ports: Vec<u16> = t_port.iter().chain(hc_port.iter()).copied().collect();
        let raw = service_points(
            name,
            s,
            info.role,
            compose_dir,
            &web_ports,
            &service_names,
            &mut points,
        );
        if let Some(image) = s.get("image").and_then(Value::as_str)
            && let Some(what) = dev_tool(image)
        {
            notices.push(ComposeNotice {
                service: Some(name.to_string()),
                message: format!(
                    "{name} : outil de développement ({what}), il serait déployé en production. Retirez-le du fichier ou placez-le sous un profil (profiles)."
                ),
            });
        }
        if info.role.is_infra()
            || matches!(info.role, Role::Job | Role::Worker)
            || enabled == Some(false)
        {
            continue;
        }
        // Indices de port, du plus sur au moins sur (B4).
        let mut evidence: Vec<(ComposePortSource, u16)> = Vec::new();
        if let Some(p) = t_port {
            evidence.push((ComposePortSource::TraefikLabel, p));
        }
        for p in expose_ports(s) {
            evidence.push((ComposePortSource::Expose, p));
        }
        let mut raw_ports: Vec<u16> = Vec::new();
        if let Some(list) = s.get("ports").and_then(Value::as_array) {
            for p in list.iter().filter_map(parse_port) {
                match port_class(&p, false, &web_ports) {
                    PortClass::Raw => raw_ports.push(p.container),
                    PortClass::Infra => {}
                    PortClass::Loopback | PortClass::Http => {
                        evidence.push((ComposePortSource::Ports, p.container));
                    }
                }
            }
        }
        if let Some(p) = hc_port {
            evidence.push((ComposePortSource::Healthcheck, p));
        }
        if let Some(p) = env_port(s) {
            evidence.push((ComposePortSource::PortVariable, p));
        }
        for p in dockerfile_expose(s, compose_dir, ctx) {
            evidence.push((ComposePortSource::DockerfileExpose, p));
        }
        let (kind, port) = if raw {
            (ComposeCandidateKind::Tcp, raw_ports.first().copied())
        } else {
            let http = evidence
                .iter()
                .find(|(_, p)| is_http(*p) || Some(*p) == t_port)
                .or(evidence.first())
                .map(|(_, p)| *p);
            (ComposeCandidateKind::Web, http)
        };
        let sources: Vec<ComposePortSource> = match (kind, port) {
            (ComposeCandidateKind::Tcp, Some(_)) => vec![ComposePortSource::Ports],
            (_, Some(p)) => {
                let mut s: Vec<ComposePortSource> = Vec::new();
                for (src, q) in &evidence {
                    if *q == p && !s.contains(src) {
                        s.push(*src);
                    }
                }
                s
            }
            _ => Vec::new(),
        };
        candidates.push(Candidate {
            info: ComposeCandidate {
                service: name.to_string(),
                kind,
                port,
                sources,
                domain: traefik_domain(&lbl),
                recommended: false,
            },
            traefik: enabled == Some(true),
            score: info.score,
        });
    }
    candidates.sort_by(|a, b| {
        b.traefik
            .cmp(&a.traefik)
            .then_with(|| {
                (a.info.kind == ComposeCandidateKind::Tcp)
                    .cmp(&(b.info.kind == ComposeCandidateKind::Tcp))
            })
            .then_with(|| b.info.port.is_some().cmp(&a.info.port.is_some()))
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| a.info.service.cmp(&b.info.service))
    });
    if let Some(first) = candidates.first_mut()
        && first.info.kind == ComposeCandidateKind::Web
        && (first.info.port.is_some() || first.score > 0)
    {
        first.info.recommended = true;
    }
    let web: Vec<&str> = candidates
        .iter()
        .filter(|c| c.info.kind == ComposeCandidateKind::Web && c.info.port.is_some())
        .map(|c| c.info.service.as_str())
        .collect();
    if web.len() > 1 {
        notices.push(ComposeNotice {
            service: None,
            message: format!(
                "Plusieurs services web ({}) : un seul service est exposé par projet pour l'instant.",
                web.join(", ")
            ),
        });
    }
    if candidates.len() > MAX_CANDIDATES {
        truncated = true;
        candidates.truncate(MAX_CANDIDATES);
    }
    let candidates: Vec<ComposeCandidate> = candidates.into_iter().map(|c| c.info).collect();
    let recommended = candidates.iter().find(|c| c.recommended);

    let env_files = env_files(
        doc,
        compose_dir,
        ctx.tree.as_ref(),
        &mut points,
        &mut truncated,
    );
    let build_targets = build_targets(doc, compose_dir, ctx, &mut points, &mut truncated);
    for (name, s) in services_of(doc) {
        let Some(path) = s.get("build").and_then(|b| dockerfile_of(compose_dir, b)) else {
            continue;
        };
        if !dockerfile_name_ok(&path) {
            notices.push(ComposeNotice {
                service: Some(name.to_string()),
                message: format!(
                    "{name} : Dockerfile non lu ({}), son nom doit contenir « dockerfile ».",
                    shown(&path)
                ),
            });
        }
    }
    if ctx.tree_truncated {
        notices.push(ComposeNotice {
            service: None,
            message: "Dépôt très volumineux : la présence des fichiers env_file n'a pas pu être vérifiée en entier.".into(),
        });
    }

    let data: HashSet<&str> = detected
        .iter()
        .filter(|s| holds_data(s.role))
        .map(|s| s.name.as_str())
        .collect();
    let mut vars: BTreeMap<String, VarAcc> = BTreeMap::new();
    collect_vars(doc, &data, &mut vars);
    let class_ctx = ClassCtx {
        infra_in_file: !data.is_empty(),
        address_to_provide: address_to_provide(doc, &vars, &ctx.env_example),
        literal_address: literal_address(doc),
        hints: &ctx.hints,
        port: recommended.and_then(|c| c.port),
    };
    let (variables, vars_truncated) = variables(vars, &ctx.env_example, &class_ctx, &mut notices);
    // Bases attendues sans service dans le fichier (tache 14), moteur par
    // moteur : images des services, schemas lus dans un defaut du fichier
    // puis dans `.env.example`.
    let raw_images: HashMap<&str, &str> = services_of(doc)
        .into_iter()
        .filter_map(|(n, s)| Some((n, s.get("image")?.as_str()?)))
        .collect();
    let mut engines: Vec<Engine> = Vec::new();
    let mut generic_service = false;
    for s in &detected {
        let image = service_image(s.image.as_deref(), raw_images.get(s.name.as_str()).copied());
        let engine = image.as_deref().and_then(|i| {
            if s.role == Role::Database {
                database_detect::engine_of_database_image(i)
            } else {
                database_detect::engine_of_image(i)
            }
        });
        match engine {
            Some(e) => engines.push(e),
            None if s.role == Role::Database => generic_service = true,
            None => {}
        }
    }
    let mut schemes = compose_schemes(doc);
    for (k, v) in &ctx.env_schemes {
        schemes.entry(k.clone()).or_insert_with(|| v.clone());
    }
    let names: Vec<&str> = variables.iter().map(|v| v.name.as_str()).collect();
    let expected_databases: Vec<ExpectedDatabaseView> =
        database_detect::expected(&names, &engines, generic_service, &schemes)
            .iter()
            .map(database_detect::ExpectedDatabase::view)
            .collect();
    let expects_database = !expected_databases.is_empty();
    let (build_args, args_truncated) = build_arg_list(doc);
    if notices.len() > MAX_NOTICES {
        truncated = true;
        notices.truncate(MAX_NOTICES);
    }

    Ok(ComposeAnalysis {
        recommended: recommended.map(|c| c.service.clone()),
        recommended_port: recommended.and_then(|c| c.port),
        suggested_domain: recommended.and_then(|c| c.domain.clone()),
        variables,
        env_files,
        build_targets,
        truncated: truncated || points.truncated || vars_truncated || args_truncated,
        points: points.list,
        candidates,
        notices,
        build_args,
        expects_database,
        expected_databases,
    })
}

/// Image d'un service pour reconnaitre son moteur : celle lue par `detect`,
/// sinon le defaut d'une image faite d'une seule variable
/// (`${PG_IMAGE:-postgres:16}`), jamais evaluee autrement.
fn service_image(detected: Option<&str>, raw: Option<&str>) -> Option<String> {
    if let Some(image) = detected {
        return Some(image.to_string());
    }
    let raw = raw?;
    let found = refs(raw);
    match found.as_slice() {
        [r] if only_reference(raw, &r.name) => r
            .default
            .as_deref()
            .filter(|d| !d.trim().is_empty() && !d.contains('$'))
            .map(str::to_string),
        _ => None,
    }
}

/// Schema d'URL (mot de `database_detect::scheme_of`) de chaque variable
/// d'un service : valeur fixee (`DATABASE_URL: postgres://…`) ou defaut
/// d'une reference (`${DATABASE_URL:-mysql://…}`). Le texte est oublie.
fn compose_schemes(doc: &Value) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut read = |key: &str, value: &str| {
        // `postgres://${DB_USER}:…@db/app` : schema en tete de la valeur.
        if let Some(s) = database_detect::scheme_of(key, value) {
            out.entry(key.to_string()).or_insert_with(|| s.to_string());
        }
        for r in refs(value) {
            if let Some(s) = r
                .default
                .as_deref()
                .and_then(|d| database_detect::scheme_of(&r.name, d))
            {
                out.entry(r.name.clone()).or_insert_with(|| s.to_string());
            }
        }
    };
    for (_, service) in services_of(doc) {
        match service.get("environment") {
            Some(Value::Object(env)) => {
                for (k, v) in env {
                    if let Some(v) = v.as_str() {
                        read(k, v);
                    }
                }
            }
            Some(Value::Array(list)) => {
                for e in list.iter().filter_map(Value::as_str) {
                    if let Some((k, v)) = e.split_once('=') {
                        read(k.trim(), v);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const F1: &str = include_str!("../../../tests/fixtures/compose-reels/docker-compose-1-.yml");
    const F2: &str = include_str!("../../../tests/fixtures/compose-reels/docker-compose-2-.yml");
    const F3: &str = include_str!("../../../tests/fixtures/compose-reels/docker-compose-3-.yml");
    const F4: &str = include_str!("../../../tests/fixtures/compose-reels/docker-compose-4-.yml");
    const APP_E: &str = include_str!("../../../tests/fixtures/compose-reels/docker-compose.yml");
    const APP_E_FRONT: &str = include_str!("../../../tests/fixtures/compose-reels/Dockerfile.txt");
    const DOCKERFILE_1: &str =
        include_str!("../../../tests/fixtures/compose-reels/Dockerfile-1-.txt");

    fn ctx(dockerfiles: &[(&str, &str)]) -> Context {
        Context {
            dockerfiles: dockerfiles
                .iter()
                .map(|(p, t)| ((*p).to_string(), Some((*t).to_string())))
                .collect(),
            ..Context::default()
        }
    }

    fn required(a: &ComposeAnalysis) -> BTreeSet<&str> {
        a.variables
            .iter()
            .filter(|v| v.need == ComposeVarNeed::Required)
            .map(|v| v.name.as_str())
            .collect()
    }

    fn point<'a>(a: &'a ComposeAnalysis, location: &str) -> &'a ComposePoint {
        a.points
            .iter()
            .find(|p| p.location == location)
            .unwrap_or_else(|| panic!("{location} absent : {:#?}", a.points))
    }

    fn candidate<'a>(a: &'a ComposeAnalysis, service: &str) -> &'a ComposeCandidate {
        a.candidates
            .iter()
            .find(|c| c.service == service)
            .unwrap_or_else(|| panic!("{service} absent : {:#?}", a.candidates))
    }

    #[test]
    fn interpolation_forms_and_escapes() {
        let found = refs("${A:?msg} ${B?} ${C:-d} ${D-${E}} ${F:+g} $G $$H $${I} ${J}");
        let got: Vec<(&str, ComposeVarForm)> =
            found.iter().map(|r| (r.name.as_str(), r.form)).collect();
        assert_eq!(
            got,
            [
                ("A", ComposeVarForm::RequiredNonEmpty),
                ("B", ComposeVarForm::Required),
                ("C", ComposeVarForm::Default),
                ("D", ComposeVarForm::Default),
                ("E", ComposeVarForm::Bare),
                ("F", ComposeVarForm::Alternative),
                ("G", ComposeVarForm::Bare),
                ("J", ComposeVarForm::Bare),
            ]
        );
        // Non fermee : la suite de la chaine n'est pas lue, sans panique.
        assert_eq!(refs("${A:-x ${B}").len(), 0);
        assert!(refs("${").is_empty());
        assert!(refs("$").is_empty());
        assert!(refs("${1A}").is_empty());
        assert_eq!(
            with_defaults("${APP_PORT:-3000}", 0).as_deref(),
            Some("3000")
        );
        assert_eq!(
            with_defaults("Host(`${D:-${E-x.example}}`) $$", 0).as_deref(),
            Some("Host(`x.example`) $")
        );
        assert_eq!(with_defaults("${X}", 0), None);
        assert_eq!(with_defaults("${X:?}", 0), None);
    }

    #[test]
    fn unterminated_references_stay_linear() {
        let s = "${a:-".repeat(50_000);
        let start = std::time::Instant::now();
        assert!(refs(&s).is_empty());
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        let nested = format!("{}x{}", "${A:-".repeat(1_000), "}".repeat(1_000));
        assert!(refs(&nested).len() <= MAX_NEST + 1);
    }

    #[test]
    fn file_1_lists_eleven_required_variables() {
        let a = analyze_text(
            F1,
            "docker-compose-1-.yml",
            &ctx(&[("Dockerfile", DOCKERFILE_1)]),
        )
        .unwrap();
        let expected: BTreeSet<&str> = [
            "APPA_OWNER_PASSWORD",
            "POSTGRES_DB",
            "BETTER_AUTH_URL",
            "APPA_APP_PASSWORD",
            "NEXT_PUBLIC_CAPTCHA_SITE_KEY",
            "MINIO_ROOT_USER",
            "SMTP_FROM",
            "POSTGRES_USER",
            "POSTGRES_PASSWORD",
            "APPA_READONLY_PASSWORD",
            "SMTP_ALLOWED_DOMAINS",
        ]
        .into();
        assert_eq!(required(&a), expected);
        // Obligatoires d'abord.
        assert!(
            a.variables[..11]
                .iter()
                .all(|v| v.need == ComposeVarNeed::Required)
        );
        let db = a
            .variables
            .iter()
            .find(|v| v.name == "POSTGRES_DB")
            .unwrap();
        assert!(
            db.places
                .contains(&"migrate.DIRECT_DATABASE_URL".to_string())
        );
        assert!(db.places.len() <= MAX_PLACES);
        let pw = a
            .variables
            .iter()
            .find(|v| v.name == "POSTGRES_PASSWORD")
            .unwrap();
        assert!(pw.secret && pw.settable);
        assert!(
            !a.variables
                .iter()
                .any(|v| v.name == "NEXT_PUBLIC_CAPTCHA_SITE_KEY" && v.secret)
        );
        let port = a.variables.iter().find(|v| v.name == "APP_PORT").unwrap();
        assert_eq!(port.need, ComposeVarNeed::Default);
        assert!(port.build);
        // Service, port, domaine (localhost : aucun).
        assert_eq!(a.recommended.as_deref(), Some("app"));
        assert_eq!(a.recommended_port, Some(3000));
        assert_eq!(
            candidate(&a, "app").sources[0],
            ComposePortSource::TraefikLabel
        );
        assert_eq!(a.suggested_domain, None);
        // container_name x7 : retire, refuse par l'agent d'aujourd'hui.
        let names: Vec<&ComposePoint> = a
            .points
            .iter()
            .filter(|p| p.construction == "container_name")
            .collect();
        assert_eq!(names.len(), 7);
        assert!(
            names
                .iter()
                .all(|p| p.action == ComposeAction::Removed
                    && p.today == Some(ComposeAction::Refused))
        );
        assert_eq!(
            point(&a, "app.build.args.APP_PORT").action,
            ComposeAction::Kept
        );
        assert_eq!(
            point(&a, "networks.internal").action,
            ComposeAction::Removed
        );
        // Etage migrate absent du Dockerfile (deps, builder, runner).
        let migrate = a
            .build_targets
            .iter()
            .find(|t| t.service == "migrate")
            .unwrap();
        assert_eq!(migrate.found, Some(false));
        assert_eq!(migrate.stages, ["deps", "builder", "runner"]);
        assert_eq!(
            point(&a, "migrate.build.target").action,
            ComposeAction::Refused
        );
        let app = a.build_targets.iter().find(|t| t.service == "app").unwrap();
        assert_eq!(app.found, Some(true));
    }

    #[test]
    fn file_2_lists_five_required_variables() {
        let a = analyze_text(F2, "docker-compose-2-.yml", &Context::default()).unwrap();
        let expected: BTreeSet<&str> = [
            "POSTGRES_PASSWORD",
            "APP_URL",
            "AUTH_SECRET",
            "ENCRYPTION_KEY",
            "CRON_SECRET",
        ]
        .into();
        assert_eq!(required(&a), expected);
        assert_eq!(a.recommended.as_deref(), Some("app"));
        assert_eq!(a.recommended_port, Some(3000));
        let loopback = point(&a, "app.ports[0]");
        assert_eq!(loopback.action, ComposeAction::Converted);
        assert_eq!(loopback.today, Some(ComposeAction::Refused));
        assert_eq!(
            point(&a, "networks.dokploy-network").action,
            ComposeAction::Removed
        );
        assert_eq!(
            point(&a, "postgres.networks.internal.aliases[0]").action,
            ComposeAction::Refused
        );
        assert_eq!(a.suggested_domain, None);
    }

    #[test]
    fn app_e_recommends_frontend_on_port_80_and_backend_is_tcp() {
        let a = analyze_text(
            APP_E,
            "docker-compose.yml",
            &ctx(&[("frontend/Dockerfile", APP_E_FRONT)]),
        )
        .unwrap();
        assert_eq!(
            a.recommended.as_deref(),
            Some("frontend"),
            "{:#?}",
            a.candidates
        );
        assert_eq!(a.recommended_port, Some(80));
        let front = candidate(&a, "frontend");
        assert!(front.sources.contains(&ComposePortSource::DockerfileExpose));
        let back = candidate(&a, "backend");
        assert_eq!(back.kind, ComposeCandidateKind::Tcp);
        assert_eq!(back.port, Some(38471));
        assert!(!back.recommended);
        let tcp = point(&a, "backend.ports[0]");
        assert_eq!(tcp.action, ComposeAction::Unsupported);
        assert!(tcp.alternative.as_deref().unwrap().contains("38471/TCP"));
        assert_eq!(
            point(&a, "frontend.build.args.VITE_API_URL").action,
            ComposeAction::Kept
        );
        // Sans healthcheck, le port vient du seul EXPOSE du Dockerfile.
        let no_hc = APP_E.replace("\"http://127.0.0.1:80/\"", "\"/dev/null\"");
        let a = analyze_text(
            &no_hc,
            "docker-compose.yml",
            &ctx(&[("frontend/Dockerfile", APP_E_FRONT)]),
        )
        .unwrap();
        assert_eq!(a.recommended.as_deref(), Some("frontend"));
        assert_eq!(a.recommended_port, Some(80));
        assert_eq!(
            candidate(&a, "frontend").sources,
            [ComposePortSource::DockerfileExpose]
        );
        // Sous-dossier : contexte relatif au fichier Compose.
        assert_eq!(
            dockerfile_paths(&detect::parse(APP_E).unwrap(), "deploy/docker-compose.yml"),
            ["deploy/backend/Dockerfile", "deploy/frontend/Dockerfile"]
        );
    }

    #[test]
    fn file_3_exposes_web_on_3000() {
        let a = analyze_text(F3, "docker-compose-3-.yml", &Context::default()).unwrap();
        assert_eq!(a.recommended.as_deref(), Some("web"));
        assert_eq!(a.recommended_port, Some(3000));
        assert_eq!(candidate(&a, "web").sources[0], ComposePortSource::Expose);
        assert!(required(&a).is_empty());
        let empty: Vec<&str> = a
            .variables
            .iter()
            .filter(|v| v.need == ComposeVarNeed::Empty)
            .map(|v| v.name.as_str())
            .collect();
        assert_eq!(empty, ["RESEND_API_KEY"]);
        let args: Vec<&ComposePoint> = a
            .points
            .iter()
            .filter(|p| p.construction == "build.args")
            .collect();
        assert_eq!(args.len(), 2);
    }

    #[test]
    fn file_4_exposes_app_and_flags_mailhog() {
        let a = analyze_text(F4, "docker-compose-4-.yml", &Context::default()).unwrap();
        assert_eq!(a.recommended.as_deref(), Some("app"));
        assert_eq!(a.recommended_port, Some(3000));
        assert!(
            a.notices
                .iter()
                .any(|n| n.service.as_deref() == Some("mailhog")
                    && n.message.contains("outil de développement")),
            "{:#?}",
            a.notices
        );
        for loc in ["db-init.cap_add[0]", "db-grants.cap_add[0]"] {
            let p = point(&a, loc);
            assert_eq!(p.action, ComposeAction::Removed);
            assert_eq!(p.today, Some(ComposeAction::Refused));
        }
        assert!(required(&a).is_empty());
        // Defaut « change-me » d'un mot de passe : signale, jamais montre.
        assert!(
            a.notices
                .iter()
                .any(|n| n.message.starts_with("POSTGRES_PASSWORD"))
        );
        let json = serde_json::to_string(&a).unwrap();
        assert!(!json.contains("change-me"), "{json}");
        let env = &a.env_files[0];
        assert_eq!(env.path, ".env");
        assert!(!env.required);
        assert_eq!(env.services, ["app", "worker"]);
        assert_eq!(env.present, None);
    }

    #[test]
    fn hostile_yaml_is_refused() {
        let mut laughs = String::from("l0: &l0 [lol,lol,lol,lol,lol,lol,lol,lol,lol]\n");
        for i in 1..9 {
            let p = i - 1;
            laughs.push_str(&format!(
                "l{i}: &l{i} [*l{p},*l{p},*l{p},*l{p},*l{p},*l{p},*l{p},*l{p},*l{p}]\n"
            ));
        }
        assert!(analyze_text(&laughs, "compose.yml", &Context::default()).is_err());
        let mut cascade = String::from("x-a: &a [");
        cascade.push_str(&"\"${A:?}\",".repeat(4_000));
        cascade.push_str("x]\nservices:\n  app:\n    command: [");
        cascade.push_str(&"*a,".repeat(4_000));
        cascade.push_str("*a]\n");
        assert_eq!(
            analyze_text(&cascade, "compose.yml", &Context::default()).unwrap_err(),
            ParseError::TooComplex
        );
        let big = format!("services: {{}}\n#{}\n", "x".repeat(300 * 1024));
        assert_eq!(
            analyze_text(&big, "compose.yml", &Context::default()).unwrap_err(),
            ParseError::TooComplex
        );
    }

    #[test]
    fn values_and_invisible_characters_never_leak() {
        let text = "services:\n  app:\n    build: .\n    environment:\n      \"A\u{202E}B\": ${DB_PASSWORD:-sentinel-value}\n      URL: \"http://u:${PASS:-hunter2}@db\"\n";
        let a = analyze_text(text, "compose.yml", &Context::default()).unwrap();
        let json = serde_json::to_string(&a).unwrap();
        assert!(!json.contains("sentinel"), "{json}");
        assert!(!json.contains("hunter2"), "{json}");
        assert!(!json.contains('\u{202E}'), "{json}");
        let v = a
            .variables
            .iter()
            .find(|v| v.name == "DB_PASSWORD")
            .unwrap();
        assert_eq!(v.places, ["app.A?B"]);
    }

    #[test]
    fn never_reads_env_as_a_dockerfile() {
        let doc = detect::parse(
            "services:\n  a:\n    build: {context: ., dockerfile: .env}\n  b:\n    build: {context: ../.., dockerfile: Dockerfile}\n  c:\n    build: ./c\n",
        )
        .unwrap();
        assert_eq!(dockerfile_paths(&doc, "compose.yml"), ["c/Dockerfile"]);
        let a = analyze(&doc, "compose.yml", &Context::default()).unwrap();
        assert_eq!(point(&a, "b.build.context").action, ComposeAction::Refused);
        assert!(a.notices.iter().any(|n| n.service.as_deref() == Some("a")));
    }

    #[test]
    fn dockerfile_stages_and_inherited_expose() {
        let stages = dockerfile_stages(
            "# syntax=docker/dockerfile:1\nFROM --platform=$X node:22 AS Base\nEXPOSE 3000/tcp 9229\nFROM base AS web\nRUN a \\\n  && b\nFROM nginx\nexpose 80\n",
        );
        assert_eq!(stages.len(), 3);
        assert_eq!(stages[0].name.as_deref(), Some("base"));
        assert_eq!(stages[1].exposed, [3000, 9229]);
        assert_eq!(stages[2].name, None);
        assert_eq!(stages[2].exposed, [80]);
    }

    #[test]
    fn env_example_gives_names_only() {
        let names = env_example_names("# c\nexport A=1\nB = secret\nlower=x\n1BAD=x\nA=2\nnoeq\n");
        assert_eq!(names, ["A", "B", "lower"]);
        let ctx = Context {
            env_example: vec!["A".into(), "EXTRA".into()],
            ..Context::default()
        };
        let a = analyze_text(
            "services:\n  app:\n    image: x\n    environment: [\"A=${A}\"]\n",
            "compose.yml",
            &ctx,
        )
        .unwrap();
        let extra = a.variables.iter().find(|v| v.name == "EXTRA").unwrap();
        assert_eq!(extra.need, ComposeVarNeed::Suggested);
        assert_eq!(a.variables.iter().filter(|v| v.name == "A").count(), 1);
        assert_eq!(
            env_example_path("deploy/compose.yml"),
            "deploy/.env.example"
        );
    }

    fn var<'a>(a: &'a ComposeAnalysis, name: &str) -> &'a ComposeVariable {
        a.variables
            .iter()
            .find(|v| v.name == name)
            .unwrap_or_else(|| panic!("{name} absente : {:#?}", a.variables))
    }

    /// Ce que l'agent fait aujourd'hui de la valeur saisie (pas encore
    /// d'interpolation par Ciphera).
    #[test]
    fn variables_say_what_happens_today() {
        let a = analyze_text(F1, "docker-compose-1-.yml", &Context::default()).unwrap();
        assert_eq!(var(&a, "APPA_OWNER_PASSWORD").today, ComposeVarToday::Fails);
        // Seulement dans une autre valeur (label Traefik) : non reportee.
        assert_eq!(var(&a, "APP_DOMAIN").today, ComposeVarToday::NotApplied);
        let a = analyze_text(APP_E, "docker-compose.yml", &Context::default()).unwrap();
        // Sous son propre nom partout : la valeur arrive au service.
        assert_eq!(var(&a, "DATABASE_URL").today, ComposeVarToday::Applied);
        // Aussi sous un autre nom (backup.PGUSER) : pas reportee la.
        assert_eq!(var(&a, "POSTGRES_USER").today, ComposeVarToday::NotApplied);
        let ctx = Context {
            env_example: vec!["EXTRA".into()],
            ..Context::default()
        };
        let a = analyze_text("services:\n  app:\n    image: x\n", "compose.yml", &ctx).unwrap();
        assert_eq!(var(&a, "EXTRA").today, ComposeVarToday::Applied);
    }

    /// Refus de l'agent que l'apercu doit annoncer (et faux refus retires).
    #[test]
    fn agent_refusals_are_mirrored() {
        let aliases: String = (0..17).map(|i| format!("a{i},")).collect();
        let text = format!(
            "foo: 1\ninclude: [x.yml]\nservices:\n  web:\n    image: nginx\n    uts: host\n    isolation: x\n    post_start: [{{command: id}}]\n    bogus: 1\n    x-ok: 1\n    security_opt: [\"no-new-privileges=true\"]\n    volumes: [\"./a:/a:ro,z\", \"./b:/b:readonly\"]\n    networks:\n      default:\n        aliases: [db]\n  db:\n    image: \"${{REGISTRY}}/pg\"\n    networks:\n      default:\n        aliases: [{aliases}]\n"
        );
        let a = analyze_text(&text, "compose.yml", &Context::default()).unwrap();
        let refused_today = |loc: &str| {
            let p = point(&a, loc);
            assert_eq!(
                p.today.unwrap_or(p.action),
                ComposeAction::Refused,
                "{loc} : {p:#?}"
            );
        };
        for loc in [
            "foo",
            "include",
            "web.uts",
            "web.isolation",
            "web.post_start",
            "web.bogus",
            "web.volumes[0]",
            "web.networks.default.aliases[0]",
            "db.image",
            "db.networks",
        ] {
            refused_today(loc);
        }
        assert!(!a.points.iter().any(|p| p.location.starts_with("web.x-")));
        assert!(
            !a.points
                .iter()
                .any(|p| p.location.starts_with("web.security_opt"))
        );
        assert_eq!(point(&a, "web.volumes[1]").action, ComposeAction::Kept);
    }

    /// Chaque cle refusee par l'agent a son point dans l'apercu.
    #[test]
    fn denied_keys_match_the_agent() {
        for (key, _) in shared::compose_rules::SERVICE_DENIED {
            let special = matches!(*key, "container_name" | "ports");
            assert!(
                special || REFUSED_KEYS.iter().any(|(k, _, _)| k == key),
                "{key} refusee par l'agent, absente de l'apercu"
            );
        }
        for (key, _, _) in REFUSED_KEYS {
            assert!(
                shared::compose_rules::SERVICE_DENIED
                    .iter()
                    .any(|(k, _)| k == key),
                "{key} refusee par l'apercu seulement"
            );
        }
    }

    /// « Pas encore pris en charge » : refuse aujourd'hui, et la raison le dit.
    #[test]
    fn unsupported_points_say_they_are_refused_today() {
        let a = analyze_text(APP_E, "docker-compose.yml", &Context::default()).unwrap();
        let p = point(&a, "backend.ports[0]");
        assert_eq!(p.today, Some(ComposeAction::Refused));
        assert!(p.reason.contains("Aujourd'hui"), "{}", p.reason);
        assert!(!p.reason.contains("En attendant, Ciphera"), "{}", p.reason);
    }

    /// Ancre de 450 `env_file` reprise par 200 services aux noms longs : la
    /// reponse reste petite et marquee partielle.
    #[test]
    fn env_file_bomb_stays_small() {
        let files: Vec<String> = (0..450).map(|i| format!("a{i}.env")).collect();
        let mut text = format!("x-f: &f [{}]\nservices:\n", files.join(","));
        for i in 0..200 {
            text.push_str(&format!("  s{i:0>62}: {{image: nginx, env_file: *f}}\n"));
        }
        let a = analyze_text(&text, "compose.yml", &Context::default()).unwrap();
        assert!(a.truncated);
        assert!(a.env_files.len() <= MAX_ENV_FILES);
        assert!(
            a.env_files
                .iter()
                .all(|f| f.services.len() <= MAX_ENV_FILE_SERVICES)
        );
        assert!(a.candidates.len() <= MAX_CANDIDATES);
        let json = serde_json::to_vec(&a).unwrap();
        assert!(json.len() < MAX_ANALYSIS_BYTES, "{} octets", json.len());
    }

    /// Valeur composee sous son propre nom (`FOO: "prefix-${FOO}"`) :
    /// l'agent remplace toute la valeur, la composition est perdue.
    #[test]
    fn own_composed_value_is_not_applied() {
        let text = "services:
  app:
    image: x
    environment:
      FOO: \"prefix-${FOO}\"
      BAR: ${BAR}
      BAZ: \"${BAZ:-x}\"
      LIST: \" $LIST \"
";
        let a = analyze_text(text, "compose.yml", &Context::default()).unwrap();
        assert_eq!(var(&a, "FOO").today, ComposeVarToday::NotApplied);
        assert_eq!(var(&a, "BAR").today, ComposeVarToday::Applied);
        assert_eq!(var(&a, "BAZ").today, ComposeVarToday::Applied);
        assert_eq!(var(&a, "LIST").today, ComposeVarToday::Applied);
        let text = "services:
  app:
    image: x
    environment: [\"PATH=/app/bin:${PATH}\", \"QUX=${QUX}\"]
";
        let a = analyze_text(text, "compose.yml", &Context::default()).unwrap();
        assert_eq!(var(&a, "PATH").today, ComposeVarToday::NotApplied);
        assert_eq!(var(&a, "QUX").today, ComposeVarToday::Applied);
    }

    /// Echantillon partage avec l'agent (`shared::compose_rules`) : les
    /// points refuses aujourd'hui sont exactement ceux de l'agent ; les
    /// valeurs vides des cles refusees sont ignorees comme chez lui.
    #[test]
    fn drift_sample_matches_the_agent() {
        let a = analyze_text(
            shared::compose_rules::DRIFT_SAMPLE,
            "compose.yml",
            &Context::default(),
        )
        .unwrap();
        let got: BTreeSet<&str> = a
            .points
            .iter()
            .filter(|p| p.today.unwrap_or(p.action) == ComposeAction::Refused)
            .map(|p| p.location.as_str())
            .collect();
        let expected: BTreeSet<&str> = shared::compose_rules::DRIFT_REFUSED
            .iter()
            .copied()
            .collect();
        assert_eq!(got, expected, "{:#?}", a.points);
    }

    /// Alias egal au nom du service lui-meme : refuse, sans parler d'un
    /// « autre » service.
    #[test]
    fn alias_equal_to_its_own_service() {
        let text = "services:
  web:
    image: x
    networks:
      default:
        aliases: [web]
";
        let a = analyze_text(text, "compose.yml", &Context::default()).unwrap();
        let p = point(&a, "web.networks.default.aliases[0]");
        assert_eq!(p.action, ComposeAction::Refused);
        assert!(p.reason.contains("d'un service du fichier"), "{}", p.reason);
        assert!(!p.reason.contains("autre"), "{}", p.reason);
    }

    /// Filet de taille : une analyse au-dela de `MAX_ANALYSIS_BYTES` n'est
    /// ni renvoyee ni gardee.
    #[test]
    fn oversized_analysis_is_refused() {
        let a = analyze_text(F3, "docker-compose-3-.yml", &Context::default()).unwrap();
        let (_, bytes) = sized(a.clone()).expect("analyse ordinaire");
        assert_eq!(bytes, serde_json::to_vec(&a).unwrap().len());
        let mut big = a;
        big.notices.push(ComposeNotice {
            service: None,
            message: "x".repeat(MAX_ANALYSIS_BYTES),
        });
        assert!(sized(big).is_none());
    }

    #[test]
    fn secret_names() {
        for s in [
            "POSTGRES_PASSWORD",
            "JWT_SECRET",
            "API_KEY",
            "GITHUB_TOKEN",
            "DATABASE_URL",
            "SENTRY_DSN",
        ] {
            assert!(looks_secret(s), "{s}");
        }
        for s in [
            "ENCRYPTION_KEY_VERSION",
            "NEXT_PUBLIC_CAPTCHA_SITE_KEY",
            "VITE_API_KEY",
            "BETTER_AUTH_SECRET_FILE",
            "POSTGRES_USER",
            "APP_PORT",
        ] {
            assert!(!looks_secret(s), "{s}");
        }
    }

    fn build_arg<'a>(a: &'a ComposeAnalysis, service: &str, name: &str) -> &'a ComposeBuildArg {
        a.build_args
            .iter()
            .find(|b| b.service == service && b.name == name)
            .unwrap_or_else(|| panic!("{service}.{name} absent : {:#?}", a.build_args))
    }

    /// C6 : `build.args` pris en charge. Le cas reel (fichier 3) n'a plus
    /// aucun point refuse a cause de ses arguments ; chaque argument dit d'ou
    /// vient sa valeur.
    #[test]
    fn build_args_are_listed_with_their_source() {
        let a = analyze_text(F3, "docker-compose-3-.yml", &Context::default()).unwrap();
        for p in a
            .points
            .iter()
            .filter(|p| p.construction.starts_with("build.args"))
        {
            assert_eq!(p.action, ComposeAction::Kept, "{p:#?}");
            assert_eq!(p.today, None, "{p:#?}");
        }
        assert!(
            !a.points
                .iter()
                .any(|p| p.today.unwrap_or(p.action) == ComposeAction::Refused),
            "{:#?}",
            a.points
        );
        let site = build_arg(&a, "web", "NEXT_PUBLIC_SITE_URL");
        assert_eq!(site.source, ComposeBuildArgSource::Variable);
        assert_eq!(site.variables, ["NEXT_PUBLIC_SITE_URL"]);
        assert!(site.has_default && !site.required && !site.secret);
        assert_eq!(a.build_args.len(), 2);
        // La valeur saisie arrive au build : plus « pas remplacee ».
        let v = a
            .variables
            .iter()
            .find(|v| v.name == "NEXT_PUBLIC_GOOGLE_SITE_VERIFICATION")
            .unwrap();
        assert_eq!(v.today, ComposeVarToday::Applied);
        assert!(v.build);

        let text = "services:
  app:
    build:
      context: .
      args:
        - MODE=prod
        - TOKEN_ARG=${SENTRY_TOKEN}
        - URL=https://${HOST}/x
        - REQ=${REQ_VAR:?}
        - BOTH=${SHARED_REQ:?}
        - PLAIN
        - \"ML=one\\ntwo\"
        - \"NUL=a\\0b\"
    environment:
      SHARED_REQ: ${SHARED_REQ}
";
        let a = analyze_text(text, "compose.yml", &Context::default()).unwrap();
        let mode = build_arg(&a, "app", "MODE");
        assert_eq!(mode.source, ComposeBuildArgSource::Literal);
        assert!(mode.variables.is_empty());
        let token = build_arg(&a, "app", "TOKEN_ARG");
        assert_eq!(token.source, ComposeBuildArgSource::Variable);
        assert!(token.secret);
        let confirm = point(&a, "app.build.args.TOKEN_ARG");
        assert_eq!(confirm.action, ComposeAction::Confirm);
        assert!(
            confirm.reason.contains("variable secrète dont il vient"),
            "{}",
            confirm.reason
        );
        // Valeur sur plusieurs lignes ou avec NUL : refusee (regle partagee
        // avec l'agent), jamais listee.
        for (arg, at, why) in [("ML", 6, "plusieurs lignes"), ("NUL", 7, "NUL")] {
            let p = point(&a, &format!("app.build.args[{at}]"));
            assert_eq!(p.action, ComposeAction::Refused, "{arg}");
            assert!(p.reason.contains(why), "{arg}: {}", p.reason);
            assert!(a.build_args.iter().all(|b| b.name != arg), "{arg}");
        }
        let url = build_arg(&a, "app", "URL");
        assert_eq!(url.source, ComposeBuildArgSource::Composed);
        assert_eq!(url.variables, ["HOST"]);
        let req = build_arg(&a, "app", "REQ");
        assert!(req.required);
        let plain = build_arg(&a, "app", "PLAIN");
        assert_eq!(plain.source, ComposeBuildArgSource::Variable);
        assert_eq!(plain.variables, ["PLAIN"]);
        let today = |n: &str| a.variables.iter().find(|v| v.name == n).unwrap().today;
        // Exigee seulement par un argument : Ciphera la verifie et la passe.
        assert_eq!(today("REQ_VAR"), ComposeVarToday::Applied);
        // Exigee par un argument mais lue aussi ailleurs : Compose echoue.
        assert_eq!(today("SHARED_REQ"), ComposeVarToday::Fails);
        assert_eq!(today("HOST"), ComposeVarToday::Applied);
        // Aucune valeur ni defaut dans la reponse.
        let json = serde_json::to_string(&a).unwrap();
        assert!(!json.contains("prod\""), "{json}");
    }

    const C9_FILE: &str = "services:
  app:
    image: example.com/app_a:1
    environment:
      NODE_ENV: ${NODE_ENV:-production}
      PORT: ${PORT:-3000}
      JWT_SECRET: ${JWT_SECRET:?}
      SESSION_SECRET: ${SESSION_SECRET:?}
      RESEND_API_KEY: ${RESEND_API_KEY}
      NEXT_PUBLIC_API_URL: ${NEXT_PUBLIC_API_URL}
      DATABASE_URL: postgres://app_a:${POSTGRES_PASSWORD}@db/app_a
  db:
    image: postgres:17
    environment:
      POSTGRES_USER: app_a
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:?}
";

    /// C9 : chaque variable est classee (a generer, a fournir, ordinaire),
    /// avec le format propose et sa source ; aucun texte du depot recopie.
    #[test]
    fn variables_are_classified_with_their_format() {
        use api_types::projects::{GenerateSpec, SecretFormat};
        let ctx = Context {
            env_example: vec!["SESSION_SECRET".into(), "CRON_SECRET".into()],
            hints: vec![FileHints {
                path: ".env.example".into(),
                facts: vec![
                    (
                        "JWT_SECRET".into(),
                        env_hints::Fact::Kind(SecretFormat::Hex),
                    ),
                    ("JWT_SECRET".into(), env_hints::Fact::Bytes(32)),
                ],
            }],
            ..Context::default()
        };
        let a = analyze_text(C9_FILE, "compose.yaml", &ctx).unwrap();

        let jwt = var(&a, "JWT_SECRET");
        assert_eq!(jwt.class, ComposeVarClass::Generate);
        assert_eq!(
            jwt.generate,
            Some(GenerateSpec {
                kind: SecretFormat::Hex,
                length: 32
            })
        );
        assert_eq!(jwt.format_from.as_deref(), Some(".env.example"));
        assert!(jwt.secret);

        let session = var(&a, "SESSION_SECRET");
        assert_eq!(session.class, ComposeVarClass::Generate);
        assert_eq!(
            session.generate,
            Some(GenerateSpec {
                kind: SecretFormat::Base64url,
                length: 32
            })
        );
        assert_eq!(session.format_from, None);

        // Mot de passe de la base du fichier : alphanumerique (place dans une
        // URL), famille d'une base.
        let pw = var(&a, "POSTGRES_PASSWORD");
        assert_eq!(pw.class, ComposeVarClass::Generate);
        assert_eq!(
            pw.generate,
            Some(GenerateSpec {
                kind: SecretFormat::Alnum,
                length: 32
            })
        );
        assert!(pw.database);

        let resend = var(&a, "RESEND_API_KEY");
        assert_eq!(resend.class, ComposeVarClass::Provide);
        assert_eq!(resend.generate, None);
        assert!(
            resend
                .purpose
                .as_deref()
                .is_some_and(|p| p.contains("Resend"))
        );

        let node = var(&a, "NODE_ENV");
        assert_eq!(node.class, ComposeVarClass::Ordinary);
        assert_eq!(node.proposed.as_deref(), Some("production"));
        assert_eq!(var(&a, "PORT").proposed.as_deref(), Some("3000"));
        assert_eq!(
            var(&a, "NEXT_PUBLIC_API_URL").class,
            ComposeVarClass::Ordinary
        );
        // Proposee par .env.example seulement : classee aussi.
        assert_eq!(var(&a, "CRON_SECRET").class, ComposeVarClass::Generate);
        // Base dans le fichier : pas de base externe attendue.
        assert!(!a.expects_database);

        // Sans service de base : DATABASE_URL attendue, base externe.
        let text = "services:
  app:
    image: example.com/app_a:1
    environment:
      DATABASE_URL: ${DATABASE_URL:?}
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD}
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        assert!(a.expects_database);
        assert_eq!(var(&a, "DATABASE_URL").class, ComposeVarClass::Provide);
        assert!(var(&a, "DATABASE_URL").database);
        // Mot de passe d'une base hors du fichier : a fournir.
        assert_eq!(var(&a, "POSTGRES_PASSWORD").class, ComposeVarClass::Provide);
    }

    /// Tache 14 : bases attendues moteur par moteur, schema lu dans un
    /// defaut du fichier ou dans `.env.example`, jamais recopie.
    #[test]
    fn compose_lists_expected_databases_by_engine() {
        let text = "services:
  app:
    image: example.com/app:1
    environment:
      DATABASE_URL: ${DATABASE_URL:-mysql://root:sentinelle@db/app}
      REDIS_URL: ${REDIS_URL}
      MONGO_URL: ${MONGO_URL}
  cache:
    image: valkey/valkey:8
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        // Ordre des variables de l'analyse (obligatoires d'abord).
        let mut got: Vec<(&str, bool, &str)> = a
            .expected_databases
            .iter()
            .map(|d| (d.engine.as_str(), d.engine_certain, d.variable.as_str()))
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                ("mongodb", true, "MONGO_URL"),
                ("mysql", true, "DATABASE_URL")
            ]
        );
        assert!(a.expects_database);
        let json = serde_json::to_string(&a).unwrap();
        assert!(!json.contains("sentinelle"), "{json}");

        // Schema de `.env.example` quand le fichier n'en donne pas.
        let text = "services:
  app:
    image: example.com/app:1
    environment:
      DATABASE_URL: ${DATABASE_URL}
";
        let ctx = Context {
            env_schemes: [("DATABASE_URL".to_string(), "mongodb".to_string())].into(),
            ..Context::default()
        };
        let a = analyze_text(text, "compose.yaml", &ctx).unwrap();
        assert_eq!(a.expected_databases.len(), 1);
        assert_eq!(a.expected_databases[0].engine, "mongodb");
        // Sans schema : PostgreSQL incertain.
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        assert_eq!(a.expected_databases[0].engine, "postgresql");
        assert!(!a.expected_databases[0].engine_certain);
        // Defaut compose de variables : schema en tete.
        let text = "services:
  app:
    image: example.com/app:1
    environment:
      - DATABASE_URL=${DATABASE_URL:-mariadb://${DB_USER}:${DB_PASSWORD}@external/app}
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        assert_eq!(a.expected_databases.len(), 1, "{:?}", a.expected_databases);
        let d = &a.expected_databases[0];
        assert_eq!(
            (d.engine.as_str(), d.variable.as_str()),
            ("mariadb", "DATABASE_URL")
        );
        assert!(d.related.contains(&"DB_USER".to_string()), "{d:?}");
        // Service de base de moteur inconnu : aucune base generique.
        let text = "services:
  app:
    image: example.com/app:1
    environment:
      DATABASE_URL: ${DATABASE_URL}
  db:
    image: cockroachdb/cockroach:v24
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        assert!(
            a.expected_databases.is_empty(),
            "{:?}",
            a.expected_databases
        );
        assert!(!a.expects_database);
    }

    /// Relecture I1 : image faite d'une variable avec defaut, image de base
    /// derivee, image inconnue : aucune base en double.
    #[test]
    fn database_service_with_variable_or_derived_image_expects_nothing() {
        for image in [
            "${PG_IMAGE:-postgres:16}",
            "bitnami/postgresql-repmgr:16",
            "example.com/acme/postgres-custom:1",
        ] {
            let text = format!(
                "services:
  app:
    image: example.com/app:1
    environment:
      DATABASE_URL: ${{DATABASE_URL}}
      POSTGRES_PASSWORD: ${{POSTGRES_PASSWORD}}
  db:
    image: {image}
    environment:
      POSTGRES_PASSWORD: ${{POSTGRES_PASSWORD}}
"
            );
            let a = analyze_text(&text, "compose.yaml", &Context::default()).unwrap();
            assert!(
                a.expected_databases.is_empty(),
                "{image} : {:?}",
                a.expected_databases
            );
            assert!(!a.expects_database, "{image}");
        }
        // Image variable sans defaut : moteur inconnu, seul Redis reste.
        let text = "services:
  app:
    image: example.com/app:1
    environment:
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD}
      REDIS_URL: ${REDIS_URL}
  db:
    image: ${DB_IMAGE}
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        let engines: Vec<&str> = a
            .expected_databases
            .iter()
            .map(|d| d.engine.as_str())
            .collect();
        assert_eq!(engines, ["redis"]);
    }

    /// D18 : un service dont le nom a un point est refuse (aperçu), avec le
    /// service nomme ; `api-internal` reste permis.
    #[test]
    fn dotted_service_name_is_refused() {
        let text = "services:
  web.db.internal:
    image: example.com/app:1
  api-internal:
    image: example.com/api:1
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        let p = point(&a, "web.db.internal");
        assert_eq!(p.construction, "nom de service");
        assert_eq!(p.action, ComposeAction::Refused);
        assert_eq!(p.today, None);
        assert!(
            a.points
                .iter()
                .all(|p| !p.location.starts_with("api-internal")
                    || p.construction != "nom de service"),
            "{:#?}",
            a.points
        );
    }

    /// C9 : un mot de passe de base n'est genere que si la base le lit, et
    /// jamais quand l'adresse de la base (qui le contient) est a saisir.
    #[test]
    fn database_passwords_are_generated_only_when_safe() {
        // La base a un mot de passe litteral ; l'application lit le sien.
        let text = "services:
  app:
    image: example.com/app_a:1
    environment:
      DB_PASSWORD: ${DB_PASSWORD}
      REDIS_PASSWORD: ${REDIS_PASSWORD}
  db:
    image: postgres:17
    environment:
      POSTGRES_PASSWORD: xxxxxxxx
  redis:
    image: redis:7
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        for name in ["DB_PASSWORD", "REDIS_PASSWORD"] {
            let v = var(&a, name);
            assert_eq!(v.class, ComposeVarClass::Provide, "{name}");
            assert_eq!(v.generate, None, "{name}");
            assert!(
                v.purpose
                    .as_deref()
                    .is_some_and(|p| p.contains("identique")),
                "{name}"
            );
        }

        // Base du fichier, adresse a saisir : le mot de passe n'est pas genere.
        let text = "services:
  app:
    image: example.com/app_a:1
    environment:
      DATABASE_URL: ${DATABASE_URL:?}
      JWT_SECRET: ${JWT_SECRET:?}
  db:
    image: postgres:17
    environment:
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:?}
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        let pw = var(&a, "POSTGRES_PASSWORD");
        assert_eq!(pw.class, ComposeVarClass::Provide);
        assert!(
            pw.purpose
                .as_deref()
                .is_some_and(|p| p.contains("adresse de la base"))
        );
        assert_eq!(var(&a, "DATABASE_URL").class, ComposeVarClass::Provide);
        // Les autres secrets restent generes.
        assert_eq!(var(&a, "JWT_SECRET").class, ComposeVarClass::Generate);

        // Adresse avec un defaut qui reprend le mot de passe : rien a
        // saisir, mot de passe genere.
        let text = text.replace(
            "${DATABASE_URL:?}",
            "${DATABASE_URL:-postgres://app_a:${POSTGRES_PASSWORD}@db/app_a}",
        );
        let a = analyze_text(&text, "compose.yaml", &Context::default()).unwrap();
        assert_eq!(
            var(&a, "POSTGRES_PASSWORD").class,
            ComposeVarClass::Generate
        );
    }

    /// C9 (I-A) : une adresse de base fixee dans le fichier (valeur ou
    /// defaut non vide) sans `${…PASSWORD…}` garde son propre mot de passe :
    /// celui du service ne peut pas etre tire a part.
    #[test]
    fn literal_database_address_blocks_generation() {
        for (address, generated) in [
            // Mot de passe litteral dans le defaut.
            (
                "${DATABASE_URL:-postgresql://postgres:postgres@db:5432/app_a}",
                false,
            ),
            // Adresse litterale, sans variable.
            ("postgresql://postgres:postgres@db/app_a", false),
            // Adresse sans mot de passe.
            ("${DATABASE_URL:-postgres://db/app_a}", false),
            // Adresse construite avec le mot de passe : coherente.
            ("postgresql://postgres:${POSTGRES_PASSWORD}@db/app_a", true),
            (
                "${DATABASE_URL:-postgresql://postgres:${POSTGRES_PASSWORD:-postgres}@db/app_a}",
                true,
            ),
        ] {
            for list in [false, true] {
                let app_env = if list {
                    format!("      - DATABASE_URL={address}\n")
                } else {
                    format!("      DATABASE_URL: {address}\n")
                };
                let text = format!(
                    "services:
  app:
    image: example.com/app_a:1
    environment:
{app_env}  db:
    image: postgres:17
    environment:
      POSTGRES_PASSWORD: ${{POSTGRES_PASSWORD:-postgres}}
"
                );
                let a = analyze_text(&text, "compose.yaml", &Context::default()).unwrap();
                let pw = var(&a, "POSTGRES_PASSWORD");
                if generated {
                    assert_eq!(pw.class, ComposeVarClass::Generate, "{address}");
                } else {
                    assert_eq!(pw.class, ComposeVarClass::Provide, "{address}");
                    assert_eq!(pw.generate, None, "{address}");
                    assert!(
                        pw.purpose
                            .as_deref()
                            .is_some_and(|p| p.contains("identique")),
                        "{address} : {:?}",
                        pw.purpose
                    );
                }
            }
        }
        // Redis : meme regle ; les autres secrets restent generes.
        let text = "services:
  app:
    image: example.com/app_a:1
    environment:
      REDIS_URL: redis://:xxxxxxxx@cache:6379
      JWT_SECRET: ${JWT_SECRET:?}
  cache:
    image: redis:7
    environment:
      REDIS_PASSWORD: ${REDIS_PASSWORD:?}
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        assert_eq!(var(&a, "REDIS_PASSWORD").class, ComposeVarClass::Provide);
        assert_eq!(var(&a, "JWT_SECRET").class, ComposeVarClass::Generate);
    }

    /// C9 : adresse de la base donnee par `env_file` / `.env.example`
    /// (aucun service ne la fixe) : a saisir, mot de passe pas genere.
    #[test]
    fn database_address_from_env_example_blocks_generation() {
        let text = "services:
  app:
    image: example.com/app_a:1
    env_file: .env
  db:
    image: postgres:17
    environment:
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:?}
";
        let ctx = Context {
            env_example: vec!["DATABASE_URL".into(), "POSTGRES_PASSWORD".into()],
            ..Context::default()
        };
        let a = analyze_text(text, "compose.yaml", &ctx).unwrap();
        assert_eq!(var(&a, "POSTGRES_PASSWORD").class, ComposeVarClass::Provide);
        assert_eq!(var(&a, "DATABASE_URL").class, ComposeVarClass::Provide);

        // Adresse ecrite dans le fichier (mot de passe interpole) : le nom de
        // `.env.example` ne compte pas, le mot de passe reste genere.
        let text = "services:
  app:
    image: example.com/app_a:1
    environment:
      DATABASE_URL: postgres://app_a:${POSTGRES_PASSWORD}@db/app_a
  db:
    image: postgres:17
    environment:
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:?}
";
        let a = analyze_text(text, "compose.yaml", &ctx).unwrap();
        assert_eq!(
            var(&a, "POSTGRES_PASSWORD").class,
            ComposeVarClass::Generate
        );
    }

    /// C9 : adresse passee sans valeur (`environment: [DATABASE_URL]`,
    /// `REDIS_URL:` vide) ou avec un defaut vide (`${DATABASE_URL:-}`) : a
    /// saisir, mot de passe pas genere.
    #[test]
    fn database_address_without_value_blocks_generation() {
        for app_env in [
            "    environment:\n      - DATABASE_URL\n",
            "    environment:\n      DATABASE_URL:\n",
            "    environment:\n      DATABASE_URL: ${DATABASE_URL:-}\n",
        ] {
            let text = format!(
                "services:
  app:
    image: example.com/app_a:1
{app_env}  db:
    image: postgres:17
    environment:
      POSTGRES_PASSWORD: ${{POSTGRES_PASSWORD:?}}
"
            );
            let a = analyze_text(&text, "compose.yaml", &Context::default()).unwrap();
            assert_eq!(
                var(&a, "POSTGRES_PASSWORD").class,
                ComposeVarClass::Provide,
                "{app_env}"
            );
        }
        // Redis : meme regle.
        let text = "services:
  app:
    image: example.com/app_a:1
    environment:
      - REDIS_URL
  redis:
    image: redis:7
    environment:
      REDIS_PASSWORD: ${REDIS_PASSWORD:?}
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        assert_eq!(var(&a, "REDIS_PASSWORD").class, ComposeVarClass::Provide);
    }

    /// C9 : les reglages `JWT_*`, `CSRF_*`, `SESSION_*` ne sont pas generes.
    #[test]
    fn secret_settings_are_ordinary() {
        let text = "services:
  app:
    image: example.com/app_a:1
    environment:
      JWT_EXPIRATION_TIME: ${JWT_EXPIRATION_TIME:-3600}
      CSRF_TRUSTED_ORIGINS: ${CSRF_TRUSTED_ORIGINS}
      SESSION_ENGINE: ${SESSION_ENGINE}
      APP_KEY: ${APP_KEY:?}
      SMTP_HOST: ${SMTP_HOST}
";
        let a = analyze_text(text, "compose.yaml", &Context::default()).unwrap();
        for name in [
            "JWT_EXPIRATION_TIME",
            "CSRF_TRUSTED_ORIGINS",
            "SESSION_ENGINE",
            "SMTP_HOST",
        ] {
            assert_eq!(var(&a, name).class, ComposeVarClass::Ordinary, "{name}");
            assert_eq!(var(&a, name).generate, None, "{name}");
        }
        // Laravel : 32 caracteres bruts.
        assert_eq!(
            var(&a, "APP_KEY").generate,
            Some(api_types::projects::GenerateSpec {
                kind: api_types::projects::SecretFormat::Alnum,
                length: 32
            })
        );
    }
}
