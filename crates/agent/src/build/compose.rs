//! Projet Compose : chaque service qui a une section `build` est construit
//! par BuildKit (frontend `dockerfile.v0`) et etiquete
//! `ciphera/<projet>-<env>/<service>:<deployment_id>`. `docker compose` ne
//! sert ici qu'a normaliser le fichier (`config`). Le build produit
//! l'ensemble a deployer (`bundle`), lance par `deploy::compose`.
//!
//! Ordre :
//! 1. fichier resolu dans le depot (liens symboliques compris), 1 Mio au plus ;
//! 2. `compose_policy::check` sur le fichier du depot, puis les fichiers
//!    qu'il fait lire a Compose (`env_file`) verifies dans le depot ;
//! 3. `docker compose --env-file /dev/null --project-directory <dossier>
//!    -f <fichier> -p cp-<UUID du projet>-<debut de l'UUID de
//!    l'environnement> config --format json` (environnement vide et `.env`
//!    du depot jamais lu : aucune variable `COMPOSE_*` ni interpolation
//!    venue du depot ; volumes nommes d'apres ce projet Compose) ;
//! 4. `compose_policy::check` sur la forme normalisee ; fichiers du depot
//!    montes en lecture seule copies (`repo_files`) ; contextes et
//!    Dockerfiles resolus dans le depot ; build de chaque service.
//!
//! Une violation de la politique est journalisee (une ligne par point a
//! corriger) puis rapportee en une seule erreur ; ce qui est accepte mais
//! neutralise (reseaux declares, nom d'un volume...) est signale au journal
//! (`compose_policy::notices`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use proto::{ImageRef, LogStream};
use serde_json::{Map, Value, json};

use super::argv::{self, AllowedBin, ValidatedArg};
use super::compose_policy::{self, PolicyError, PolicyViolation, env_file_paths, lexical};
use super::dockerfile::{self, DockerfileTarget, split_file};
use super::repo_files;
use super::{BuildBackend, BuildError, ProgressSink, Staged, Targets, Workdir, confine};

/// Taille maximale du fichier Compose lu.
pub const MAX_COMPOSE_BYTES: u64 = 1 << 20;

/// Document Compose (forme du depot ou normalisee) et ses dossiers : `root`
/// (racine du depot) et `base` (dossier du projet Compose), canoniques.
#[derive(Clone, Debug)]
pub struct ComposeFile {
    pub(crate) doc: Value,
    /// Sortie de `docker compose config` (reseau `default` et noms de
    /// volumes poses par Compose acceptes).
    pub(crate) normalized: bool,
    pub(crate) root: PathBuf,
    pub(crate) base: PathBuf,
}

fn parse_error(reason: &'static str) -> PolicyViolation {
    PolicyViolation {
        path: "(fichier)".into(),
        reason: reason.into(),
    }
}

impl ComposeFile {
    /// Fichier du depot (YAML ; cles de fusion `<<` appliquees).
    pub fn from_yaml(text: &str, root: &Path, base: &Path) -> Result<Self, PolicyViolation> {
        let mut yaml: serde_norway::Value =
            serde_norway::from_str(text).map_err(|_| parse_error("YAML illisible"))?;
        yaml.apply_merge()
            .map_err(|_| parse_error("cle de fusion YAML invalide"))?;
        let doc =
            serde_json::to_value(&yaml).map_err(|_| parse_error("YAML non pris en charge"))?;
        Ok(Self {
            doc,
            normalized: false,
            root: root.to_path_buf(),
            base: base.to_path_buf(),
        })
    }

    /// Sortie JSON de `docker compose config --format json`.
    pub fn from_normalized_json(
        bytes: &[u8],
        root: &Path,
        base: &Path,
    ) -> Result<Self, PolicyViolation> {
        let doc = serde_json::from_slice(bytes)
            .map_err(|_| parse_error("sortie de Compose illisible"))?;
        Ok(Self {
            doc,
            normalized: true,
            root: root.to_path_buf(),
            base: base.to_path_buf(),
        })
    }

    fn services(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.doc
            .get("services")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
    }
}

/// Fichier d'environnement de Compose : vide. Le `.env` du depot n'est donc
/// jamais lu (ni pour l'interpolation, ni pour les variables `COMPOSE_*`
/// que Compose y prendrait : nom de projet, fichiers, profils...).
pub const COMPOSE_ENV_FILE: &str = "/dev/null";

/// `docker compose --env-file /dev/null --project-directory <base>
/// -f <file> -p <name> config --format json`, HOME dans le dossier du
/// build. Environnement vide (`argv::command`) : aucune variable
/// `COMPOSE_*` ; nom de projet et fichier viennent des arguments seuls.
pub fn config_command(
    base: &ValidatedArg,
    file: &ValidatedArg,
    project: &ValidatedArg,
    home: &ValidatedArg,
) -> Command {
    let mut cmd = argv::command(
        AllowedBin::DockerCompose,
        &[
            ValidatedArg::lit("--env-file"),
            ValidatedArg::lit(COMPOSE_ENV_FILE),
            ValidatedArg::lit("--project-directory"),
            base.clone(),
            ValidatedArg::lit("-f"),
            file.clone(),
            ValidatedArg::lit("-p"),
            project.clone(),
            ValidatedArg::lit("config"),
            ValidatedArg::lit("--format"),
            ValidatedArg::lit("json"),
        ],
    );
    cmd.env("HOME", home.as_str());
    cmd
}

/// Fichiers lus par Compose a la normalisation (`env_file` des services ;
/// le `.env` du projet ne l'est jamais, voir `COMPOSE_ENV_FILE`) : dans le
/// depot, liens symboliques compris. Un fichier absent n'est pas lu
/// (Compose echoue s'il est exige).
fn check_read_files(file: &ComposeFile, src: &str) -> Result<(), BuildError> {
    let mut paths = Vec::new();
    for (_, svc) in file.services() {
        if let Some(v) = svc.get("env_file") {
            for p in env_file_paths(v).unwrap_or_default() {
                paths.push(lexical(&file.base, p));
            }
        }
    }
    for p in paths {
        if std::fs::symlink_metadata(&p).is_err() {
            continue;
        }
        confine(src, &file.root, &p)?;
    }
    Ok(())
}

/// Service construit : nom et Dockerfile resolu.
struct ServiceBuild {
    name: ValidatedArg,
    target: DockerfileTarget,
}

fn service_builds(file: &ComposeFile, src: &str) -> Result<Vec<ServiceBuild>, BuildError> {
    let mut out = Vec::new();
    for (name, svc) in file.services() {
        let Some(build) = svc.get("build") else {
            continue;
        };
        let name = ValidatedArg::name(name).map_err(|_| {
            BuildError::Compose(format!(
                "service {name:?} : nom de service construit hors de [a-z0-9-]"
            ))
        })?;
        let (context, dockerfile, target) = match build {
            Value::String(c) => (c.as_str(), "Dockerfile", None),
            Value::Object(b) => (
                b.get("context").and_then(Value::as_str).unwrap_or("."),
                b.get("dockerfile")
                    .and_then(Value::as_str)
                    .unwrap_or("Dockerfile"),
                b.get("target").and_then(Value::as_str),
            ),
            _ => return Err(BuildError::Compose("section build invalide".into())),
        };
        let (context, ctx_canon) = confine(src, &file.root, &lexical(&file.base, context))?;
        if !ctx_canon.is_dir() {
            return Err(BuildError::Path(
                "contexte de build : pas un dossier".into(),
            ));
        }
        let (df, df_canon) = confine(src, &file.root, &lexical(&ctx_canon, dockerfile))?;
        if !df_canon.is_file() {
            return Err(BuildError::Path(
                "le Dockerfile n'est pas un fichier".into(),
            ));
        }
        let (dir, filename) = split_file(&df)?;
        let target = target
            .map(|t| ValidatedArg::name(&t.to_ascii_lowercase()))
            .transpose()?;
        out.push(ServiceBuild {
            name,
            target: DockerfileTarget {
                context,
                dir,
                filename,
                target,
            },
        });
    }
    Ok(out)
}

/// Politique appliquee a `file` ; chaque violation est d'abord ecrite au
/// journal du deploiement (la cause d'echec, bornee, n'en garde que le
/// debut).
async fn checked(sink: &ProgressSink, file: &ComposeFile) -> Result<(), BuildError> {
    if let Err(e) = compose_policy::check(file) {
        log_violations(sink, &e).await;
        return Err(e.into());
    }
    Ok(())
}

async fn log_violations(sink: &ProgressSink, e: &PolicyError) {
    sink.log(
        LogStream::Stderr,
        &format!(
            "{} : {} point(s) à corriger",
            compose_policy::REFUSED,
            e.violations.len()
        ),
    )
    .await;
    for v in &e.violations {
        sink.log(LogStream::Stderr, &format!("- {v}")).await;
    }
}

/// Montages `bind` de la forme normalisee (tous en lecture seule, dans le
/// depot : verifie par la politique) : chemin source de chacun, dans
/// l'ordre des services puis des volumes.
fn bind_sources(file: &ComposeFile) -> Vec<String> {
    let mut out = Vec::new();
    for (_, svc) in file.services() {
        for v in svc
            .get("volumes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if v.get("type").and_then(Value::as_str) == Some("bind")
                && let Some(source) = v.get("source").and_then(Value::as_str)
            {
                out.push(source.to_string());
            }
        }
    }
    out
}

/// Copie les chemins du depot montes par les services (`bind_sources`)
/// dans `files` (`repo_files`, dossier du build, recree) ; renvoie le
/// numero de copie de chaque source. Une source qui sort du depot (lien
/// symbolique) ou absente : refusee.
async fn copy_mounts(
    sink: &ProgressSink,
    file: &ComposeFile,
    src: &str,
    files: &Path,
) -> Result<BTreeMap<String, usize>, BuildError> {
    let mut numbers: BTreeMap<String, usize> = BTreeMap::new();
    let mut copies: Vec<PathBuf> = Vec::new();
    for source in bind_sources(file) {
        if numbers.contains_key(&source) {
            continue;
        }
        let shown = Path::new(&source)
            .strip_prefix(&file.root)
            .unwrap_or(Path::new(&source))
            .display()
            .to_string();
        let (_, canon) = confine(src, &file.root, Path::new(&source))
            .map_err(|e| BuildError::Path(format!("montage {shown} : {e}")))?;
        // Meme chemin resolu par deux sources : une seule copie.
        let n = match copies.iter().position(|c| *c == canon) {
            Some(n) => n,
            None => {
                copies.push(canon);
                copies.len() - 1
            }
        };
        numbers.insert(source, n);
    }
    repo_files::remove_dir(files);
    if copies.is_empty() {
        return Ok(numbers);
    }
    repo_files::private_dir(files).map_err(|e| BuildError::Workdir(e.to_string()))?;
    let mut budget = repo_files::Budget::default();
    for (n, canon) in copies.iter().enumerate() {
        let rel = canon.strip_prefix(&file.root).unwrap_or(canon);
        let copied = repo_files::copy(canon, &files.join(n.to_string()), &mut budget)
            .map_err(|e| BuildError::Path(format!("montage {} : {e}", rel.display())))?;
        let mut line = format!(
            "fichiers du dépôt copiés pour un montage en lecture seule : {} ({} fichier(s), {} octets)",
            rel.display(),
            copied.files,
            copied.bytes
        );
        if copied.skipped > 0 {
            line.push_str(&format!(
                ", {} lien(s) symbolique(s) ou fichier(s) spécial(aux) non copié(s)",
                copied.skipped
            ));
        }
        sink.log(LogStream::Stdout, &line).await;
    }
    Ok(numbers)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn build<B: BuildBackend>(
    backend: &B,
    sink: &ProgressSink,
    workdir: &Workdir,
    src: &ValidatedArg,
    targets: &Targets,
    socket: &ValidatedArg,
    user_path: &ValidatedArg,
    service: &str,
    staged: &mut Vec<Staged>,
    files: &Path,
) -> Result<String, BuildError> {
    let src = src.as_str();
    let home = ValidatedArg::path(&workdir.home())?;
    let root = std::fs::canonicalize(src)
        .map_err(|e| BuildError::Path(format!("depot introuvable : {e}")))?;
    let (file_arg, file_canon) = confine(src, &root, &Path::new(src).join(user_path.as_str()))?;
    let meta = std::fs::metadata(&file_canon).map_err(|e| BuildError::Compose(e.to_string()))?;
    if !meta.is_file() || meta.len() > MAX_COMPOSE_BYTES {
        return Err(BuildError::Compose(
            "fichier absent ou trop grand (1 Mio au plus)".into(),
        ));
    }
    let (base_arg, _) = split_file(&file_arg)?;
    let base = file_canon
        .parent()
        .ok_or_else(|| BuildError::Path("dossier du fichier Compose".into()))?
        .to_path_buf();
    let text =
        std::fs::read_to_string(&file_canon).map_err(|e| BuildError::Compose(e.to_string()))?;

    let raw = ComposeFile::from_yaml(&text, &root, &base)?;
    checked(sink, &raw).await?;
    for notice in compose_policy::notices(&raw) {
        sink.log(LogStream::Stderr, &notice).await;
    }
    check_read_files(&raw, src)?;

    let project = targets.compose_project()?;
    let cache = targets.cache_scope()?;
    let json = backend
        .exec(
            AllowedBin::DockerCompose,
            config_command(&base_arg, &file_arg, &project, &home),
            sink,
            true,
        )
        .await?;
    let normalized = ComposeFile::from_normalized_json(&json, &root, &base)?;
    checked(sink, &normalized).await?;
    if !normalized.services().any(|(name, _)| name == service) {
        return Err(BuildError::Compose(format!(
            "service expose {service:?} absent du fichier"
        )));
    }
    let mounts = copy_mounts(sink, &normalized, src, files).await?;
    let mut built = Vec::new();
    for s in service_builds(&normalized, src)? {
        let staging = targets.staging(Some(&s.name));
        let staging =
            dockerfile::build_target(backend, sink, workdir, socket, &s.target, &cache, &staging)
                .await?;
        let target = targets.service_tag(&s.name);
        built.push((s.name.as_str().to_string(), target.clone()));
        staged.push(Staged { staging, target });
    }
    Ok(bundle(&normalized, &built, &mounts))
}

/// Ensemble a deployer, depuis la forme normalisee :
/// - chaque section `build` remplacee par l'image construite du service ;
/// - `env_file` retire (deja fusionne dans `environment` ; le depot
///   n'existera plus au deploiement) ;
/// - reseaux neutralises : aucun reseau declare (section `networks` racine
///   retiree), chaque service sur le seul reseau `default` (remplace au
///   deploiement par le reseau du projet), avec ses alias ;
/// - volumes du projet nommes `<projet Compose>_<cle>`, quel que soit leur
///   `name` ;
/// - montages du depot (`mounts` : source -> numero de copie) remplaces par
///   le repere de leur copie (`repo_files::marker`), en lecture seule, sans
///   creation du chemin.
pub fn bundle(
    normalized: &ComposeFile,
    built: &[(String, ImageRef)],
    mounts: &BTreeMap<String, usize>,
) -> String {
    let mut doc = normalized.doc.clone();
    let project = doc.get("name").and_then(Value::as_str).map(String::from);
    let Some(root) = doc.as_object_mut() else {
        return doc.to_string();
    };
    root.remove("networks");
    if let (Some(project), Some(volumes)) = (
        project.as_deref(),
        root.get_mut("volumes").and_then(Value::as_object_mut),
    ) {
        for (key, v) in volumes.iter_mut() {
            if v.is_null() {
                *v = Value::Object(Map::new());
            }
            if let Some(v) = v.as_object_mut() {
                v.insert("name".into(), Value::String(format!("{project}_{key}")));
            }
        }
    }
    if let Some(services) = root.get_mut("services").and_then(Value::as_object_mut) {
        for (name, svc) in services.iter_mut() {
            let Some(svc) = svc.as_object_mut() else {
                continue;
            };
            svc.remove("env_file");
            if svc.remove("build").is_some()
                && let Some((_, image)) = built.iter().find(|(n, _)| n == name)
            {
                svc.insert("image".into(), Value::String(image.0.clone()));
            }
            let aliases = service_aliases(svc.get("networks"));
            let default = if aliases.is_empty() {
                Value::Null
            } else {
                json!({ "aliases": aliases })
            };
            svc.insert("networks".into(), json!({ "default": default }));
            for v in svc
                .get_mut("volumes")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                let Some(v) = v.as_object_mut() else {
                    continue;
                };
                if v.get("type").and_then(Value::as_str) != Some("bind") {
                    continue;
                }
                let n = v
                    .get("source")
                    .and_then(Value::as_str)
                    .and_then(|s| mounts.get(s))
                    .copied();
                // Source sans copie : laissee telle quelle, refusee par
                // `check_bundle` au deploiement.
                if let Some(n) = n {
                    v.insert("source".into(), Value::String(repo_files::marker(n)));
                    v.insert("read_only".into(), Value::Bool(true));
                    v.insert("bind".into(), json!({ "create_host_path": false }));
                }
            }
        }
    }
    doc.to_string()
}

/// Alias d'un service sur tous ses reseaux (`networks.<reseau>.aliases`),
/// sans doublon, dans l'ordre.
pub fn service_aliases(networks: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for cfg in networks
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(Map::values)
    {
        for a in cfg
            .get("aliases")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !out.iter().any(|x| x == a) {
                out.push(a.to_string());
            }
        }
    }
    out
}
