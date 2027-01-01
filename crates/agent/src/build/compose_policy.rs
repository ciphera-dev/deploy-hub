//! Politique des fichiers Compose, appliquee avant tout `docker compose`
//! (sur le fichier du depot) puis sur sa forme normalisee
//! (`docker compose config`), et de nouveau au deploiement sur l'ensemble
//! enregistre (`check_bundle`). Liste blanche : une cle inconnue est
//! refusee. Toutes les violations sont collectees (`PolicyError`), chacune
//! avec son emplacement et une phrase d'action.
//!
//! Refuses (une app deployee n'a aucun privilege de l'hote) : `privileged`,
//! `network_mode`, `pid`, `ipc`, `devices`, `security_opt` autre que
//! `no-new-privileges`, `ports` publies (c'est le proxy qui expose),
//! volumes externes ou avec pilote, montage d'un chemin de l'hote, montage
//! du depot en ecriture, `include`, `extends` vers un autre fichier,
//! `env_file` et contexte ou Dockerfile de build hors du depot,
//! entitlements et reseau du build, nom de service avec un point au build
//! (il deviendrait un alias sur le reseau d'une base, D18 ; un ensemble
//! deja enregistre reste deployable sans base), reseau declare ou
//! rejoint `ciphera-db-*` (reseaux des bases managees).
//!
//! Acceptes sous condition :
//! - `cap_add` : seulement `ALLOWED_CAP_ADD` (profil par defaut de Docker,
//!   moins les capacites sensibles et celles que Ciphera retire a tout
//!   conteneur, `docker::APP_CAP_DROP`) ;
//! - `logging` : pilote `json-file` ou `local`, options `max-size`
//!   (`MAX_LOG_SIZE` au plus), `max-file` (`MAX_LOG_FILES` au plus) et
//!   `compress` seulement ;
//! - `ulimits` : `nofile`, `nproc`, `memlock` bornes, `core` a 0 ;
//!   `rtprio`, `rttime`, `nice` et les autres refuses ;
//! - alias reseau : jamais le nom d'un service, ni `ciphera-*`, ni
//!   `*.internal` ;
//! - montages longs : sous-cles en liste blanche (`volume.nocopy`,
//!   `tmpfs.size`, `tmpfs.mode`, `bind.create_host_path`) ;
//! - dossier ou fichier du depot monte en lecture seule
//!   (`./chemin:/cible:ro`) : le build en copie le contenu
//!   (`repo_files`), l'ensemble enregistre ne designe que cette copie
//!   (`repo_files::MARKER`).
//!
//! Acceptes et neutralises (avertissement au journal, `notices`) :
//! reseaux declares (jamais crees ni rejoints : chaque service reste sur le
//! reseau du projet, seuls ses `aliases` sont gardes), `name` d'un volume
//! (le volume reste `<projet Compose>_<cle>`), `name` racine (Ciphera garde
//! son nom de projet Compose).
//!
//! Les chemins sont verifies ici sans toucher au disque (forme lexicale) ;
//! les liens symboliques sont verifies par `compose` (`confine`).
//!
//! Tout texte du fichier recopie dans un message (cle, nom, valeur) est
//! nettoye et borne (`shown`).

use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};
use shared::ids::DeploymentId;

use super::compose::ComposeFile;
use super::repo_files;

/// Cle refusee, avec son emplacement (`services.web.privileged`) et une
/// phrase d'action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyViolation {
    pub path: String,
    pub reason: String,
}

impl fmt::Display for PolicyViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} : {}", self.path, self.reason)
    }
}

impl std::error::Error for PolicyViolation {}

/// Toutes les violations d'un fichier (une au moins).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyError {
    pub violations: Vec<PolicyViolation>,
}

impl PolicyError {
    /// Emplacements des violations, dans l'ordre du fichier.
    pub fn paths(&self) -> Vec<&str> {
        self.violations.iter().map(|v| v.path.as_str()).collect()
    }
}

impl From<PolicyViolation> for PolicyError {
    fn from(v: PolicyViolation) -> Self {
        Self {
            violations: vec![v],
        }
    }
}

/// Debut du message d'un fichier refuse (lu par le panneau pour l'afficher
/// en liste : `web/src/features/deployments/format.ts`).
pub const REFUSED: &str = "Fichier Compose refuse";
/// Separateur des violations dans le message.
pub const SEPARATOR: &str = " ; ";
/// Taille au plus du message (octets) : la cause d'echec gardee par l'agent
/// et le plan de controle est bornee a 512 ; la liste complete est au
/// journal du deploiement.
pub const MAX_SUMMARY_BYTES: usize = 500;
/// Taille au plus (octets) d'un point du message.
pub const MAX_ITEM_BYTES: usize = 240;
/// Taille au plus (octets) d'un texte du fichier (cle, nom, valeur) recopie
/// dans le journal ou le message.
pub const MAX_SHOWN_BYTES: usize = 128;

/// Texte du fichier recopie dans un message : caracteres de controle (dont
/// les retours a la ligne) et de mise en forme invisibles (bidi, largeur
/// nulle) remplaces par `?`, `;` (separateur des points, lu par le panneau)
/// par `,`.
pub fn clean(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            ';' => ',',
            c if c.is_control() || invisible(c) => '?',
            c => c,
        })
        .collect()
}

/// `clean`, borne a `MAX_SHOWN_BYTES` octets.
pub fn shown(s: &str) -> String {
    truncate(&clean(s), MAX_SHOWN_BYTES)
}

/// Caracteres de mise en forme invisibles : liste partagee avec l'analyse
/// du plan de controle (`shared::text::invisible`).
pub(crate) fn invisible(c: char) -> bool {
    shared::text::invisible(c)
}

/// `s` borne a `max` octets (sur une limite de caractere), `...` a la fin
/// s'il est coupe.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max.saturating_sub(3);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.violations.len();
        let mut out = if n > 1 {
            format!("{REFUSED} ({n} points a corriger) : ")
        } else {
            format!("{REFUSED} : ")
        };
        let mut shown = 0;
        for v in &self.violations {
            // Chaque point est borne : la mention des points non affiches
            // tient toujours dans le message.
            let item = truncate(&v.to_string(), MAX_ITEM_BYTES);
            let sep = if shown == 0 { "" } else { SEPARATOR };
            // Place gardee pour la mention des violations non affichees.
            let reserve = if shown + 1 < n { 80 } else { 0 };
            if shown > 0 && out.len() + sep.len() + item.len() + reserve > MAX_SUMMARY_BYTES {
                break;
            }
            out.push_str(sep);
            out.push_str(&item);
            shown += 1;
        }
        if shown < n {
            out.push_str(SEPARATOR);
            out.push_str(&format!(
                "et {} autre(s), liste complete dans le journal du deploiement",
                n - shown
            ));
        }
        f.write_str(&out)
    }
}

impl std::error::Error for PolicyError {}

type Checked = Result<(), PolicyError>;

/// Violation ; l'emplacement (fait de cles du fichier) est nettoye et borne
/// (`shown`), la raison nettoyee (`clean`).
fn violation(path: impl Into<String>, reason: impl Into<String>) -> PolicyViolation {
    PolicyViolation {
        path: shown(&path.into()),
        reason: clean(&reason.into()),
    }
}

const OUTSIDE: &str = "chemin hors du depot ou invalide : utilisez un chemin relatif du depot";

// Listes et regles partagees avec l'apercu du plan de controle
// (`compose_analysis`).
use shared::compose_rules::{
    self as rules, BUILD_ARGS_KEY, BUILD_DENIED, BUILD_KEYS, Finding, MOUNT_OPTIONS, ROOT_KEYS,
    SECURITY_OPTS, SERVICE_DENIED, SERVICE_KEYS, UNSUPPORTED, is_empty,
};
pub use shared::compose_rules::{
    IGNORED_NETWORK_KEYS, LOG_DRIVERS, MAX_ALIASES, MAX_LOG_FILES, MAX_LOG_SIZE, MAX_MEMLOCK,
    MAX_NOFILE, MAX_NPROC, MAX_REPLICAS, allowed_ulimit, parse_size, replica_count, valid_alias,
    valid_service_name,
};

/// Capacites qu'un service peut ajouter (`cap_add`, avec ou sans prefixe
/// `CAP_`, casse indifferente) : celles du profil par defaut de Docker,
/// moins celles que Ciphera retire a tout conteneur d'application
/// (`docker::APP_CAP_DROP` : `NET_RAW`, `MKNOD`, `AUDIT_WRITE`, `SETPCAP`).
/// Les capacites hors de ce profil (`DAC_READ_SEARCH`, `SYS_ADMIN`,
/// `NET_ADMIN`, `SYS_PTRACE`, `ALL`...) n'y sont jamais. Docker applique
/// `cap_add` apres `cap_drop` : une capacite ajoutee ici l'emporte meme sur
/// un `cap_drop: [ALL]`, jamais au-dela de ce profil.
pub const ALLOWED_CAP_ADD: &[&str] = &[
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

/// Nom d'une capacite sans prefixe `CAP_`, en majuscules ; `None` si ce
/// n'est pas un nom de capacite (`[A-Z0-9_]`).
pub fn normalize_cap(cap: &str) -> Option<String> {
    let upper = cap.trim().to_ascii_uppercase();
    let name = upper.strip_prefix("CAP_").unwrap_or(&upper).to_string();
    let ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    ok.then_some(name)
}

/// Capacite acceptee dans `cap_add`.
pub fn allowed_cap(cap: &str) -> bool {
    normalize_cap(cap).is_some_and(|c| ALLOWED_CAP_ADD.contains(&c.as_str()))
}

/// Cles d'un reseau declare, acceptees puisque le reseau n'est jamais cree.
const NETWORK_DECLARATION_KEYS: &[&str] = &[
    "name",
    "driver",
    "driver_opts",
    "external",
    "internal",
    "attachable",
    "ipam",
    "labels",
    "enable_ipv6",
    "enable_ipv4",
];

/// Applique la politique a `file` (forme du depot ou normalisee). Aucune
/// image interne de Ciphera (`shared::images::is_internal_ref`).
pub fn check(file: &ComposeFile) -> Checked {
    check_with(file, None)
}

/// Politique de l'ensemble a deployer (forme normalisee reecrite par
/// `compose::bundle` : images construites a la place des sections `build`,
/// reseaux neutralises, noms de volumes du projet, copies des fichiers du
/// depot) : une image interne n'y est acceptee que si c'est l'image
/// construite du service lui-meme par le build du deploiement `built_by`
/// (`built_image_of`).
pub fn check_bundle(file: &ComposeFile, built_by: DeploymentId) -> Checked {
    check_with(file, Some(built_by))
}

/// Image construite du service `service` par le build du deploiement
/// `built_by` : `ciphera.invalid/<depot>/<service>:<built_by>`, ou son
/// ancien nom `ciphera/<depot>/<service>:<built_by>` (deploiement anterieur,
/// nom enregistre). Comparaison exacte, sans normalisation.
pub fn built_image_of(image: &str, service: &str, built_by: DeploymentId) -> bool {
    if !crate::docker::valid_image(image) {
        return false;
    }
    let Some(rest) = image
        .strip_prefix(shared::images::INTERNAL_PREFIX)
        .or_else(|| image.strip_prefix(shared::images::LEGACY_PREFIX))
    else {
        return false;
    };
    let Some((path, tag)) = rest.rsplit_once(':') else {
        return false;
    };
    let mut parts = path.split('/');
    let (Some(repo), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !repo.is_empty() && repo != "staging" && name == service && tag == built_by.to_string()
}

/// Forme verifiee.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Fichier du depot (YAML).
    Repo,
    /// Sortie de `docker compose config` au build.
    Normalized,
    /// Ensemble enregistre, reverifie au deploiement.
    Bundle(DeploymentId),
}

struct Policy<'a> {
    file: &'a ComposeFile,
    mode: Mode,
    out: Vec<PolicyViolation>,
}

fn check_with(file: &ComposeFile, bundle: Option<DeploymentId>) -> Checked {
    let mode = match (bundle, file.normalized) {
        (Some(d), _) => Mode::Bundle(d),
        (None, true) => Mode::Normalized,
        (None, false) => Mode::Repo,
    };
    let mut p = Policy {
        file,
        mode,
        out: Vec::new(),
    };
    p.document();
    if p.out.is_empty() {
        Ok(())
    } else {
        Err(PolicyError { violations: p.out })
    }
}

impl Policy<'_> {
    fn deny(&mut self, path: impl Into<String>, reason: impl Into<String>) {
        self.out.push(violation(path, reason));
    }

    /// Constats d'une regle partagee (`shared::compose_rules`) sous `at`.
    fn deny_all(&mut self, at: &str, findings: Vec<Finding>) {
        for (suffix, reason) in findings {
            self.deny(format!("{at}{suffix}"), reason);
        }
    }

    /// Table attendue ; sinon violation et `None`.
    fn table<'v>(&mut self, value: &'v Value, path: &str) -> Option<&'v Map<String, Value>> {
        let t = value.as_object();
        if t.is_none() {
            self.deny(path, "table attendue");
        }
        t
    }

    fn document(&mut self) {
        let Some(doc) = self.file.doc.as_object() else {
            self.deny("(racine)", "document Compose attendu (table YAML)");
            return;
        };
        let project = doc.get("name").and_then(Value::as_str);
        for (key, value) in doc {
            match key.as_str() {
                "services" => self.services(value),
                "volumes" => self.top_volumes(project, value),
                "networks" => self.top_networks(project, value),
                k if k.starts_with("x-") || ROOT_KEYS.contains(&k) => {}
                "include" => self.deny(
                    "include",
                    "fichier inclus : copiez ses services dans ce fichier",
                ),
                other => self.deny(other, UNSUPPORTED),
            }
        }
    }

    fn services(&mut self, value: &Value) {
        let Some(services) = self.table(value, "services") else {
            return;
        };
        for (name, svc) in services {
            let at = format!("services.{name}");
            // Au build seulement (D18) : un ensemble deja enregistre se
            // redeploie tel quel ; il ne rejoint jamais une base
            // (`ComposePlan::join_databases` le refuse).
            if !matches!(self.mode, Mode::Bundle(_)) && !valid_service_name(name) {
                self.deny(&at, DOTTED_SERVICE);
            }
            let Some(svc) = self.table(svc, &at) else {
                continue;
            };
            for (key, v) in svc {
                let path = format!("{at}.{key}");
                if let Some((_, reason)) = SERVICE_DENIED.iter().find(|(k, _)| k == key) {
                    if !is_empty(v) {
                        self.deny(path, *reason);
                    }
                    continue;
                }
                if key.starts_with("x-") {
                    continue;
                }
                if !SERVICE_KEYS.contains(&key.as_str()) {
                    self.deny(path, UNSUPPORTED);
                    continue;
                }
                match key.as_str() {
                    "image" => self.image(v, &path, name),
                    "build" => self.build(v, &path),
                    "volumes" => self.service_volumes(v, &path),
                    "env_file" => self.env_file(v, &path),
                    "security_opt" => self.security_opt(v, &path),
                    "networks" => self.service_networks(v, &path),
                    "extends" => self.extends(v, &path),
                    "deploy" => self.deploy(v, &path),
                    "scale" => self.replicas(v, &path),
                    "labels" => self.labels(v, &path),
                    "cap_add" => self.cap_add(v, &path),
                    "logging" => self.logging(v, &path),
                    "ulimits" => self.ulimits(v, &path),
                    _ => {}
                }
            }
        }
    }

    /// Reference d'image d'un service : jamais une image interne de Ciphera
    /// (normalisee : `docker.io/`, `index.docker.io/`,
    /// `registry-1.docker.io/` retires ; voir `shared::validate::image`),
    /// sauf, dans l'ensemble a deployer, l'image construite du service.
    fn image(&mut self, value: &Value, path: &str, service: &str) {
        let built_by = match self.mode {
            Mode::Bundle(d) => Some(d),
            _ => None,
        };
        match value.as_str() {
            Some(i) if built_by.is_some_and(|d| built_image_of(i, service, d)) => {}
            Some(i) if shared::validate::image(i).is_ok() => {}
            Some(i) if shared::images::is_internal_ref(i) => self.deny(
                path,
                "image interne de Ciphera (reservee) : utilisez une image publique ou une section build",
            ),
            _ => self.deny(
                path,
                "reference d'image invalide : utilisez registre/depot:etiquette",
            ),
        }
    }

    fn build(&mut self, value: &Value, path: &str) {
        let (context, dockerfile) = match value {
            Value::String(ctx) => (Some(ctx.as_str()), None),
            Value::Object(b) => {
                for (key, v) in b {
                    let at = format!("{path}.{key}");
                    if key == BUILD_ARGS_KEY {
                        // Arguments de build (regle partagee) ; la syntaxe des
                        // interpolations n'est relue que dans le fichier du
                        // depot (la forme normalisee est interpolee).
                        let raw = matches!(self.mode, Mode::Repo);
                        self.deny_all(&at, rules::build_args(v, raw));
                        continue;
                    }
                    if let Some((_, reason)) = BUILD_DENIED.iter().find(|(k, _)| k == key) {
                        if !is_empty(v) {
                            self.deny(at, *reason);
                        }
                        continue;
                    }
                    if !BUILD_KEYS.contains(&key.as_str()) {
                        self.deny(at, UNSUPPORTED);
                    } else if !v.is_string() {
                        self.deny(at, "texte attendu");
                    }
                }
                (
                    b.get("context").and_then(Value::as_str),
                    b.get("dockerfile").and_then(Value::as_str),
                )
            }
            _ => {
                self.deny(path, "table attendue");
                return;
            }
        };
        let file = self.file;
        let Some(ctx) = inside(file, &file.base, context.unwrap_or(".")) else {
            self.deny(format!("{path}.context"), OUTSIDE);
            return;
        };
        if let Some(df) = dockerfile
            && inside(file, &ctx, df).is_none()
        {
            self.deny(format!("{path}.dockerfile"), OUTSIDE);
        }
    }

    fn service_volumes(&mut self, value: &Value, path: &str) {
        let Some(items) = value.as_array() else {
            self.deny(path, "liste attendue");
            return;
        };
        for (i, item) in items.iter().enumerate() {
            let at = format!("{path}[{i}]");
            match item {
                Value::String(short) => self.short_volume(short, &at),
                Value::Object(long) => self.long_volume(long, &at),
                _ => self.deny(at, "volume invalide"),
            }
        }
    }

    /// `source:cible[:options]` (fichier du depot seulement : la forme
    /// normalisee est toujours longue).
    fn short_volume(&mut self, short: &str, at: &str) {
        let parts: Vec<&str> = short.split(':').collect();
        // Une lettre seule devant `:` : lecteur Windows (`C:\...`), jamais
        // pris pour un volume nomme.
        if parts.len() >= 2 && parts[0].len() == 1 && parts[0].as_bytes()[0].is_ascii_alphabetic() {
            self.deny(
                at,
                "lecteur Windows ou volume d'une seule lettre : utilisez un volume nomme d'au moins deux caracteres, ou ./chemin:/cible:ro",
            );
            return;
        }
        // Une seule partie : volume anonyme (chemin du conteneur).
        if parts.len() < 2 || named_volume(parts[0]) {
            return;
        }
        let source = parts[0];
        if self.mode != Mode::Repo || !relative_source(source) {
            self.deny(at, BIND_HOST);
            return;
        }
        if inside(self.file, &self.file.base, source).is_none() {
            self.deny(at, BIND_OUTSIDE);
            return;
        }
        if rules::short_mount_invalid(&parts) {
            self.deny(at, rules::SHORT_MOUNT_INVALID);
            return;
        }
        let opts: Vec<&str> = parts
            .get(2)
            .map(|o| o.split(',').collect())
            .unwrap_or_default();
        if let Some(bad) = opts.iter().find(|o| !MOUNT_OPTIONS.contains(*o)) {
            self.deny(
                at,
                format!(
                    "option de montage {} refusee : gardez seulement :ro",
                    shown(bad)
                ),
            );
            return;
        }
        if opts.is_empty() {
            self.deny(at, BIND_WRITE);
        }
    }

    fn long_volume(&mut self, long: &Map<String, Value>, at: &str) {
        match long.get("type").and_then(Value::as_str) {
            Some("volume") => {
                self.deny_all(at, rules::long_mount_keys(long));
                if let Some(source) = long.get("source") {
                    match source.as_str() {
                        Some(s) if named_volume(s) => {}
                        _ => self.deny(at, BIND_HOST),
                    }
                }
            }
            Some("tmpfs") => self.deny_all(at, rules::long_mount_keys(long)),
            Some("bind") => self.bind(long, at),
            Some(other) => self.deny(
                format!("{at}.type"),
                format!(
                    "type de montage {} refuse : utilisez volume, tmpfs ou bind (chemin du depot en lecture seule)",
                    shown(other)
                ),
            ),
            None => self.deny(at, BIND_HOST),
        }
    }

    /// Montage `bind` (forme longue) : lecture seule, d'un chemin du depot
    /// (fichier du depot : relatif ; normalise : absolu, dans le depot) ou,
    /// dans l'ensemble enregistre, de la copie faite au build
    /// (`repo_files::MARKER<n>`).
    fn bind(&mut self, long: &Map<String, Value>, at: &str) {
        self.deny_all(at, rules::long_mount_keys(long));
        if long
            .get("target")
            .and_then(Value::as_str)
            .is_none_or(|t| !t.starts_with('/'))
        {
            self.deny(format!("{at}.target"), "chemin absolu du conteneur attendu");
        }
        let source = long.get("source").and_then(Value::as_str);
        let ok = match (self.mode, source) {
            (_, None) => false,
            (Mode::Bundle(_), Some(s)) => repo_files::parse_marker(s).is_some(),
            (Mode::Repo, Some(s)) => {
                if !relative_source(s) && !s.starts_with(|c: char| c.is_ascii_alphanumeric()) {
                    self.deny(at, BIND_HOST);
                    return;
                }
                inside(self.file, &self.file.base, s).is_some()
            }
            (Mode::Normalized, Some(s)) => {
                Path::new(s).has_root() && inside(self.file, &self.file.base, s).is_some()
            }
        };
        if !ok {
            let reason = if matches!(self.mode, Mode::Bundle(_)) {
                BIND_HOST
            } else {
                BIND_OUTSIDE
            };
            self.deny(at, reason);
            return;
        }
        if long.get("read_only") != Some(&Value::Bool(true)) {
            self.deny(at, BIND_WRITE);
        }
    }

    fn env_file(&mut self, value: &Value, path: &str) {
        let Some(paths) = env_file_paths(value) else {
            self.deny(path, "liste de fichiers attendue");
            return;
        };
        for (i, p) in paths.into_iter().enumerate() {
            if inside(self.file, &self.file.base, p).is_none() {
                self.deny(format!("{path}[{i}]"), OUTSIDE);
            }
        }
    }

    /// Etiquettes d'un service, en table ou en liste `cle=valeur`.
    fn labels(&mut self, value: &Value, path: &str) {
        let reserved = match value {
            Value::Object(map) => map.keys().any(|k| reserved_label(k)),
            Value::Array(items) => {
                let mut reserved = false;
                for item in items {
                    let Some(entry) = item.as_str() else {
                        self.deny(path, "texte attendu");
                        return;
                    };
                    reserved |= reserved_label(entry.split('=').next().unwrap_or(entry));
                }
                reserved
            }
            Value::Null => false,
            _ => {
                self.deny(path, "table ou liste attendue");
                return;
            }
        };
        if reserved {
            self.deny(
                path,
                "etiquette reservee a Ciphera (dev.ciphera.*) : renommez-la",
            );
        }
    }

    fn security_opt(&mut self, value: &Value, path: &str) {
        let Some(items) = value.as_array() else {
            self.deny(path, "liste attendue");
            return;
        };
        if items
            .iter()
            .any(|item| !item.as_str().is_some_and(|o| SECURITY_OPTS.contains(&o)))
        {
            self.deny(
                path,
                "option de securite assouplie : gardez seulement no-new-privileges:true",
            );
        }
    }

    /// Reseaux d'un service. Fichier du depot et forme normalisee : tout
    /// reseau nomme est accepte puis neutralise (le service reste sur le
    /// reseau du projet) ; seuls ses `aliases` sont gardes. Ensemble
    /// enregistre : le seul reseau `default`, avec au plus des alias.
    fn service_networks(&mut self, value: &Value, path: &str) {
        let bundle = matches!(self.mode, Mode::Bundle(_));
        let mut aliases = 0;
        match value {
            Value::Null => {}
            Value::Array(names) => {
                for (i, n) in names.iter().enumerate() {
                    let at = format!("{path}[{i}]");
                    if n.as_str().is_some_and(rules::reserved_network_name) {
                        self.deny(at, DATABASE_NETWORK);
                        continue;
                    }
                    let ok = n.as_str().is_some_and(|name| !bundle || name == "default");
                    if !ok {
                        self.deny(at, NETWORK_IN_BUNDLE);
                    }
                }
            }
            Value::Object(nets) => {
                for (net, cfg) in nets {
                    let at = format!("{path}.{net}");
                    if rules::reserved_network_name(net) {
                        self.deny(at, DATABASE_NETWORK);
                        continue;
                    }
                    if bundle && net != "default" {
                        self.deny(at, NETWORK_IN_BUNDLE);
                        continue;
                    }
                    if cfg.is_null() {
                        continue;
                    }
                    let Some(cfg) = self.table(cfg, &at) else {
                        continue;
                    };
                    for (k, v) in cfg {
                        let at = format!("{at}.{k}");
                        match k.as_str() {
                            "aliases" => aliases += self.aliases(v, &at),
                            k if !bundle && IGNORED_NETWORK_KEYS.contains(&k) => {}
                            _ => self.deny(at, UNSUPPORTED),
                        }
                    }
                }
            }
            _ => self.deny(path, "liste ou table attendue"),
        }
        if aliases > MAX_ALIASES {
            self.deny(
                path,
                format!("trop d'alias ({MAX_ALIASES} au plus par service) : retirez-en"),
            );
        }
    }

    /// Alias d'un service ; renvoie leur nombre.
    fn aliases(&mut self, value: &Value, path: &str) -> usize {
        let Some(items) = value.as_array() else {
            if !value.is_null() {
                self.deny(path, "liste attendue");
            }
            return 0;
        };
        let services = self.file.doc.get("services").and_then(Value::as_object);
        for (i, a) in items.iter().enumerate() {
            let at = format!("{path}[{i}]");
            match a.as_str() {
                Some(a) if services.is_some_and(|s| s.contains_key(a)) => self.deny(
                    at,
                    "alias egal au nom d'un service du fichier : choisissez un autre alias",
                ),
                Some(a) if valid_alias(a) => {}
                _ => self.deny(
                    at,
                    "alias invalide : lettres minuscules, chiffres, - et . (63 caracteres au plus, prefixe ciphera- et suffixe .internal reserves a Ciphera)",
                ),
            }
        }
        items.len()
    }

    /// Limites `ulimits` (regle partagee).
    fn ulimits(&mut self, value: &Value, path: &str) {
        self.deny_all(path, rules::ulimits(value));
    }

    fn extends(&mut self, value: &Value, path: &str) {
        match value {
            Value::String(_) => {}
            Value::Object(o) if o.keys().all(|k| k == "service") => {}
            Value::Object(o) if o.contains_key("file") => self.deny(
                format!("{path}.file"),
                "service d'un autre fichier : copiez-le dans ce fichier",
            ),
            _ => self.deny(path, UNSUPPORTED),
        }
    }

    fn replicas(&mut self, value: &Value, path: &str) {
        if let Some(reason) = rules::replicas(value) {
            self.deny(path, reason);
        }
    }

    /// Section `deploy` (regle partagee).
    fn deploy(&mut self, value: &Value, path: &str) {
        self.deny_all(path, rules::deploy(value));
    }

    fn cap_add(&mut self, value: &Value, path: &str) {
        let items = match value {
            Value::Null => return,
            Value::Array(items) => items,
            _ => {
                self.deny(path, "liste attendue");
                return;
            }
        };
        for (i, item) in items.iter().enumerate() {
            let at = format!("{path}[{i}]");
            let Some(cap) = item.as_str().and_then(normalize_cap) else {
                self.deny(at, "nom de capacite invalide : retirez-le");
                continue;
            };
            if ALLOWED_CAP_ADD.contains(&cap.as_str()) {
                continue;
            }
            let cap = shown(&cap);
            let reason = if crate::docker::APP_CAP_DROP.contains(&cap.as_str()) {
                format!("capacite {cap} retiree par Ciphera a tous les conteneurs : retirez-la")
            } else {
                format!(
                    "capacite {cap} refusee (sensible ou hors du profil par defaut de Docker) : retirez-la"
                )
            };
            self.deny(at, reason);
        }
    }

    /// Section `logging` (regle partagee).
    fn logging(&mut self, value: &Value, path: &str) {
        self.deny_all(path, rules::logging(value));
    }

    /// Volumes du projet : nommes, sans pilote ni options (un pilote `local`
    /// avec `o: bind` monterait un chemin de l'hote), jamais externes. Un
    /// `name` est accepte puis ignore (le volume reste `<projet>_<cle>`,
    /// propre au projet) ; dans l'ensemble enregistre, il vaut exactement
    /// `<projet>_<cle>`.
    fn top_volumes(&mut self, project: Option<&str>, value: &Value) {
        let Some(volumes) = self.table(value, "volumes") else {
            return;
        };
        for (key, v) in volumes {
            let at = format!("volumes.{key}");
            if !named_volume(key) {
                self.deny(at, "nom de volume invalide : lettres, chiffres, _ . -");
                continue;
            }
            if v.is_null() {
                continue;
            }
            let Some(cfg) = self.table(v, &at) else {
                continue;
            };
            for (k, val) in cfg {
                let at = format!("{at}.{k}");
                match k.as_str() {
                    "labels" => {}
                    "external" if is_empty(val) => {}
                    "external" => self.deny(
                        at,
                        "volume externe : retirez external (Ciphera cree le volume, propre au projet)",
                    ),
                    "driver" | "driver_opts" => self.deny(
                        at,
                        "pilote de volume (chemin de l'hote) : retirez driver et driver_opts",
                    ),
                    "name" => {
                        let ok = match self.mode {
                            Mode::Bundle(_) => project
                                .is_some_and(|p| val.as_str() == Some(&format!("{p}_{key}"))),
                            _ => val.is_string(),
                        };
                        if !ok {
                            self.deny(at, "nom de volume hors du projet : retirez name");
                        }
                    }
                    _ => self.deny(at, UNSUPPORTED),
                }
            }
        }
    }

    /// Reseaux declares. Fichier du depot et forme normalisee : acceptes,
    /// jamais crees ni rejoints (`compose::bundle` les retire). Ensemble
    /// enregistre : seulement le reseau `default` pose par Compose (ancien
    /// ensemble), remplace au deploiement par le reseau du projet.
    fn top_networks(&mut self, project: Option<&str>, value: &Value) {
        let Some(nets) = self.table(value, "networks") else {
            return;
        };
        let bundle = matches!(self.mode, Mode::Bundle(_));
        for (key, v) in nets {
            let at = format!("networks.{key}");
            let named = v.get("name").and_then(Value::as_str);
            if rules::reserved_network_name(key) || named.is_some_and(rules::reserved_network_name)
            {
                self.deny(at, DATABASE_NETWORK);
                continue;
            }
            if bundle && key != "default" {
                self.deny(at, NETWORK_IN_BUNDLE);
                continue;
            }
            if v.is_null() {
                continue;
            }
            let Some(cfg) = self.table(v, &at) else {
                continue;
            };
            for (k, val) in cfg {
                let ok = if bundle {
                    match k.as_str() {
                        "name" => {
                            project.is_some_and(|p| val.as_str() == Some(&format!("{p}_default")))
                        }
                        "ipam" | "external" => is_empty(val),
                        "labels" => true,
                        "driver" => val.as_str() == Some("bridge"),
                        _ => false,
                    }
                } else {
                    NETWORK_DECLARATION_KEYS.contains(&k.as_str())
                };
                if !ok {
                    let reason = if bundle {
                        NETWORK_IN_BUNDLE
                    } else {
                        UNSUPPORTED
                    };
                    self.deny(format!("{at}.{k}"), reason);
                }
            }
        }
    }
}

const DOTTED_SERVICE: &str = "nom de service avec un point : renommez-le (lettres, chiffres, - et _), le point est reserve aux alias des bases de Ciphera";
const DATABASE_NETWORK: &str = "reseau reserve aux bases de Ciphera (ciphera-db-*) : retirez-le, Ciphera rattache lui-meme l'environnement lie a sa base";
const NETWORK_IN_BUNDLE: &str = "reseau declare dans l'ensemble enregistre : refaites le build (les reseaux sont neutralises au build)";
const BIND_HOST: &str = "chemin de l'hote : utilisez un volume nomme, ou un chemin relatif du depot en lecture seule (./dossier:/cible:ro)";
const BIND_OUTSIDE: &str =
    "chemin hors du depot : montez un fichier ou un dossier du depot (./chemin:/cible:ro)";
const BIND_WRITE: &str = "montage du depot en ecriture : ajoutez :ro (read_only: true), ou utilisez un volume nomme pour les donnees ecrites";

/// Source relative d'un montage du depot (`.`, `./...`, `../...`).
fn relative_source(s: &str) -> bool {
    s == "." || s == ".." || s.starts_with("./") || s.starts_with("../")
}

/// Chemin d'un fichier ou dossier du depot : sans `$` ni caractere de shell,
/// et dans le depot une fois resolu depuis `base` (forme lexicale).
fn inside(file: &ComposeFile, base: &Path, value: &str) -> Option<PathBuf> {
    let allowed = !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'));
    if !allowed {
        return None;
    }
    let joined = lexical(base, value);
    joined.starts_with(&file.root).then_some(joined)
}

/// `base` + `value` sans toucher au disque : `.` ignore, `..` remonte.
pub(crate) fn lexical(base: &Path, value: &str) -> PathBuf {
    let candidate = if Path::new(value).has_root() {
        PathBuf::from(value)
    } else {
        base.join(value)
    };
    let mut out = PathBuf::new();
    for c in candidate.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn named_volume(name: &str) -> bool {
    let mut b = name.bytes();
    b.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && b.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

/// Chemins d'un `env_file` (texte, liste de textes ou de `{path, ...}`).
pub(crate) fn env_file_paths(value: &Value) -> Option<Vec<&str>> {
    match value {
        Value::String(p) => Some(vec![p.as_str()]),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::String(p) => Some(p.as_str()),
                Value::Object(o) => o.get("path").and_then(Value::as_str),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// Prefixe des etiquettes posees par Ciphera (projet, environnement,
/// deploiement) : un fichier Compose ne peut pas les forger.
const RESERVED_LABEL_PREFIX: &str = "dev.ciphera.";

fn reserved_label(key: &str) -> bool {
    key.trim_start()
        .to_ascii_lowercase()
        .starts_with(RESERVED_LABEL_PREFIX)
}

/// Avertissements du journal du deploiement pour un fichier accepte
/// (forme du depot) : ce qui est accepte mais neutralise ou ignore.
pub fn notices(file: &ComposeFile) -> Vec<String> {
    let mut out = Vec::new();
    let Some(doc) = file.doc.as_object() else {
        return out;
    };
    if let Some(name) = doc.get("name").and_then(Value::as_str) {
        out.push(format!(
            "avertissement : name '{}' ignore, Ciphera garde son propre nom de projet Compose",
            shown(name)
        ));
    }
    let mut networks: Vec<String> = doc
        .get("networks")
        .and_then(Value::as_object)
        .map(|n| n.keys().cloned().collect())
        .unwrap_or_default();
    let mut ignored = Vec::new();
    let services = doc.get("services").and_then(Value::as_object);
    for (svc, cfg) in services.into_iter().flatten() {
        match cfg.get("networks") {
            Some(Value::Array(names)) => {
                networks.extend(names.iter().filter_map(Value::as_str).map(String::from));
            }
            Some(Value::Object(nets)) => {
                for (net, c) in nets {
                    networks.push(net.clone());
                    for k in c.as_object().into_iter().flat_map(Map::keys) {
                        if IGNORED_NETWORK_KEYS.contains(&k.as_str()) {
                            ignored.push(shown(&format!("services.{svc}.networks.{net}.{k}")));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut networks: Vec<String> = networks.iter().map(String::as_str).map(shown).collect();
    networks.sort();
    networks.dedup();
    if !networks.is_empty() {
        out.push(format!(
            "avertissement : reseaux declares neutralises (jamais crees ni rejoints) : {}. Chaque service reste sur le reseau du projet, ses alias sont gardes",
            listed(&networks)
        ));
    }
    if !ignored.is_empty() {
        out.push(format!(
            "avertissement : reglages reseau ignores (adresses attribuees par Docker sur le reseau du projet) : {}",
            listed(&ignored)
        ));
    }
    for (key, v) in doc
        .get("volumes")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        if let Some(name) = v.get("name").and_then(Value::as_str) {
            let key = shown(key);
            out.push(format!(
                "avertissement : volumes.{key}.name '{}' ignore, le volume reste propre au projet (<projet Compose>_{key})",
                shown(name)
            ));
        }
    }
    out
}

/// Noms listes dans un avertissement : `NOTICE_ITEMS` au plus, puis le
/// nombre des autres.
fn listed(items: &[String]) -> String {
    let mut out = items
        .iter()
        .take(NOTICE_ITEMS)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > NOTICE_ITEMS {
        out.push_str(&format!(" et {} autre(s)", items.len() - NOTICE_ITEMS));
    }
    out
}

/// Noms au plus dans une ligne d'avertissement.
const NOTICE_ITEMS: usize = 20;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_keeps_ordinary_text_and_replaces_invisible_characters() {
        // Texte ordinaire d'un message de la politique : inchange (sauf `;`).
        let normal = "services.web.ports[0] : retirer (ports publies) ; voir é ü 日本";
        assert_eq!(
            clean(normal),
            "services.web.ports[0] : retirer (ports publies) , voir é ü 日本"
        );
        for ch in [
            '\u{00AD}',
            '\u{061C}',
            '\u{180E}',
            '\u{200B}',
            '\u{2028}',
            '\u{2029}',
            '\u{202E}',
            '\u{2066}',
            '\u{FE0F}',
            '\u{FEFF}',
            '\u{E0041}',
        ] {
            assert_eq!(clean(&format!("a{ch}b")), "a?b", "U+{:04X}", ch as u32);
        }
    }
}
