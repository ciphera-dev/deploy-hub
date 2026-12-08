//! Arguments de build d'un projet Compose (`build.args`), resolus depuis le
//! fichier du depot (Compose C6) et passes a BuildKit en
//! `--opt build-arg:NOM=VALEUR` (`ValidatedArg::build_arg`).
//!
//! - Valeur litterale : telle quelle (`$$` -> `$`) ; `NOM` seul (ou
//!   `NOM: null`) : la variable du projet de meme nom, sinon rien (defaut du
//!   Dockerfile) ; `${VAR}`, `${VAR:-d}`, `${VAR-d}`... : la variable du
//!   projet (`BuildSpec::build_args`), sinon le defaut ; `${VAR:?}` sans
//!   valeur : refuse avant tout appel a Compose ou BuildKit, message qui
//!   nomme `VAR`.
//! - Une valeur qui vient d'une variable secrete n'est passee que si le
//!   couple (argument, variable) est confirme (« Figer cette valeur secrete
//!   dans l'image ») pour l'environnement : sinon le build est refuse,
//!   message qui nomme l'argument, la variable et la facon de confirmer. Le
//!   plan de controle ne transmet que la valeur des secrets cites par une
//!   confirmation ; un secret non transmis est traite comme absent
//!   (`${S:-d}` prend le defaut, avec un avertissement au journal), et un
//!   argument qui prendrait sa valeur (`${S}`, `${S:?}`, `S` seul) est refuse.
//! - Valeur d'une seule ligne, sans NUL (`build_arg_value_problem`) ; au
//!   plus `MAX_BUILD_ARGS` arguments par service, `extends` compris.
//! - `docker compose config` tourne toujours sans environnement : une
//!   variable exigee (`${VAR:?}`) par un argument seulement y recoit le
//!   repere `CONFIG_PLACEHOLDER`, jamais sa valeur (`config_placeholders`).
//! - Les valeurs ne sont jamais ecrites sur le disque ni au journal ; elles
//!   ne vivent que dans la commande `buildctl` (visibles dans
//!   `/proc/<pid>/cmdline` du noeud le temps du build, comme pour
//!   `docker build --build-arg` : voir `docs/operations/compose.md`).
//! - `extends` du meme fichier suivi ([`MAX_EXTENDS`] niveaux) : les
//!   arguments du service de base, remplaces nom par nom par ceux du service.

use std::collections::{BTreeMap, HashMap, HashSet};

use proto::{BuildArgs, BuildVar};
use serde_json::Value;
use shared::compose_rules::{
    self as rules, BUILD_ARGS_KEY, BuildArgEntry, MAX_BUILD_ARG_VALUE, MAX_BUILD_ARGS,
    MAX_BUILD_ARGS_BYTES, Template, TemplateError, TemplateOp,
};

use super::BuildError;
use super::argv::ValidatedArg;
use super::compose::ComposeFile;
use super::compose_policy::shown;

/// Niveaux d'`extends` suivis au plus.
pub const MAX_EXTENDS: usize = 8;

/// Arguments resolus, par service, et variables a donner a
/// `docker compose config` avec le repere.
#[derive(Debug, Default)]
pub struct Resolved {
    by_service: BTreeMap<String, Vec<ValidatedArg>>,
    placeholders: Vec<String>,
    warnings: Vec<String>,
}

impl Resolved {
    /// Arguments du service (dans l'ordre du fichier).
    pub fn for_service(&self, service: &str) -> &[ValidatedArg] {
        self.by_service.get(service).map_or(&[], Vec::as_slice)
    }

    /// Variables exigees par un argument seulement (`${VAR:?}`), renseignees :
    /// `docker compose config` les recoit avec `CONFIG_PLACEHOLDER`.
    pub fn config_placeholders(&self) -> &[String] {
        &self.placeholders
    }

    /// Avertissements pour le journal du build (secret non transmis
    /// remplace par le defaut du fichier) : noms seulement, jamais de valeur.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

fn services(doc: &Value) -> Option<&serde_json::Map<String, Value>> {
    doc.get("services").and_then(Value::as_object)
}

fn parent(svc: &Value) -> Option<&str> {
    match svc.get("extends")? {
        Value::String(s) => Some(s),
        Value::Object(o) => o.get("service").and_then(Value::as_str),
        _ => None,
    }
}

/// Entrees effectives de `build.args` du service `name` : chaine `extends`
/// (base d'abord), un nom remplace par le service qui le redefinit.
fn effective_entries(doc: &Value, name: &str) -> Vec<BuildArgEntry> {
    let Some(all) = services(doc) else {
        return Vec::new();
    };
    let mut chain = Vec::new();
    let mut current = Some(name);
    while let Some(n) = current {
        if chain.len() > MAX_EXTENDS || chain.contains(&n) {
            break;
        }
        let Some(svc) = all.get(n) else {
            break;
        };
        chain.push(n);
        current = parent(svc);
    }
    let mut out: Vec<BuildArgEntry> = Vec::new();
    for n in chain.iter().rev() {
        let Some(args) = all
            .get(*n)
            .and_then(|s| s.get("build"))
            .and_then(Value::as_object)
            .and_then(|b| b.get(BUILD_ARGS_KEY))
        else {
            continue;
        };
        for e in rules::build_arg_entries(args).0 {
            match out.iter_mut().find(|o| o.name == e.name) {
                Some(o) => *o = e,
                None => out.push(e),
            }
        }
    }
    out
}

/// `name` est cite (`$name`, `${name...}`) dans `text`.
fn mentions(text: &str, name: &str) -> bool {
    let name_char = |c: char| c.is_ascii_alphanumeric() || c == '_';
    [format!("${{{name}"), format!("${name}")].iter().any(|p| {
        text.match_indices(p.as_str())
            .any(|(i, _)| !text[i + p.len()..].starts_with(name_char))
    })
}

/// Texte du fichier hors des `build.args` (cles et valeurs), pour savoir si
/// une variable y est citee.
fn outside_args(doc: &Value) -> String {
    let mut doc = doc.clone();
    if let Some(all) = doc.get_mut("services").and_then(Value::as_object_mut) {
        for svc in all.values_mut() {
            if let Some(b) = svc.get_mut("build").and_then(Value::as_object_mut) {
                b.remove(BUILD_ARGS_KEY);
            }
        }
    }
    doc.to_string()
}

struct Vars<'a> {
    by_key: HashMap<&'a str, &'a BuildVar>,
    confirmed: HashSet<(&'a str, &'a str)>,
}

impl<'a> Vars<'a> {
    fn new(args: Option<&'a BuildArgs>) -> Self {
        let mut by_key = HashMap::new();
        let mut confirmed = HashSet::new();
        if let Some(a) = args {
            for v in &a.vars {
                by_key.insert(v.key.as_str(), v);
            }
            for c in &a.confirmed {
                confirmed.insert((c.arg.as_str(), c.variable.as_str()));
            }
        }
        Self { by_key, confirmed }
    }

    /// Valeur de la variable ; `None` : absente, ou secret non transmis.
    fn value(&self, key: &str) -> Option<&'a str> {
        self.by_key
            .get(key)
            .and_then(|v| v.value.as_ref())
            .map(|v| v.expose())
    }

    /// Secret qui a une valeur (un secret vide ne fige rien).
    fn secret(&self, key: &str) -> bool {
        self.by_key
            .get(key)
            .is_some_and(|v| v.secret && v.value.as_ref().is_none_or(|x| !x.expose().is_empty()))
    }

    /// Secret dont le plan de controle n'a pas transmis la valeur.
    fn withheld(&self, key: &str) -> bool {
        self.by_key
            .get(key)
            .is_some_and(|v| v.secret && v.value.is_none())
    }

    fn confirmed(&self, arg: &str, variable: &str) -> bool {
        self.confirmed.contains(&(arg, variable))
    }
}

fn refused(message: String) -> BuildError {
    BuildError::Compose(message)
}

/// Refus d'un argument qui prendrait la valeur de la variable secrete
/// `secret` sans confirmation du couple.
fn unconfirmed(arg: &str, service: &str, secret: &str) -> BuildError {
    refused(format!(
        "argument de build {arg} (service {service}) : vient de la variable secrete {secret}, il resterait lisible dans l'historique de l'image. Pour le figer quand meme, cochez « Figer cette valeur secrete dans l'image » pour {arg} et {secret} dans Variables du projet (arguments de build secrets), puis redeployez ; sinon passez la valeur en variable d'execution du service"
    ))
}

/// Valeur d'une entree (`None` : argument non passe) et variables recopiees ;
/// `warnings` recoit les secrets non transmis remplaces par un defaut.
fn entry_value(
    e: &BuildArgEntry,
    vars: &Vars<'_>,
    service: &str,
    warnings: &mut Vec<String>,
) -> Result<Option<(String, Vec<String>)>, BuildError> {
    let Some(text) = &e.value else {
        // `NOM` seul : la variable du projet de meme nom, sinon rien.
        if vars.withheld(&e.name) {
            return Err(unconfirmed(&e.name, service, &e.name));
        }
        return Ok(vars
            .value(&e.name)
            .map(|v| (v.to_string(), vec![e.name.clone()])));
    };
    let template = Template::parse(text).map_err(|_| {
        refused(format!(
            "argument de build {} (service {service}) : interpolation invalide",
            e.name
        ))
    })?;
    // Secret non transmis : absent. Cite directement (sa valeur serait
    // recopiee) : refus ; derriere un defaut ou `:+` : avertissement.
    for r in template.refs() {
        if !vars.withheld(&r.name) {
            continue;
        }
        match r.op {
            TemplateOp::Plain | TemplateOp::Required | TemplateOp::RequiredNonEmpty => {
                return Err(unconfirmed(&e.name, service, &r.name));
            }
            TemplateOp::DefaultIfEmpty
            | TemplateOp::DefaultIfUnset
            | TemplateOp::AltIfNonEmpty
            | TemplateOp::AltIfSet => warnings.push(format!(
                "argument de build {arg} (service {service}) : la variable secrete {var} n'est pas transmise (aucune confirmation), elle compte comme absente. Pour passer sa valeur, cochez « Figer cette valeur secrete dans l'image » pour {arg} et {var} dans Variables du projet",
                arg = e.name,
                var = r.name
            )),
        }
    }
    match template.eval(|n| vars.value(n)) {
        Ok(r) => Ok(Some((r.value, r.used))),
        Err(TemplateError::Missing(var)) => Err(refused(format!(
            "argument de build {} (service {service}) : la variable {var} est exigee (${{{var}:?}}) mais n'a pas de valeur ; ajoutez-la dans Variables du projet, puis redeployez",
            e.name
        ))),
        Err(TemplateError::Invalid(_)) => Err(refused(format!(
            "argument de build {} (service {service}) : interpolation invalide",
            e.name
        ))),
    }
}

/// Resout les `build.args` de chaque service de `raw` (fichier du depot,
/// deja verifie par la politique) avec les variables de `args` (`None` :
/// plan de controle plus ancien, valeurs du fichier seulement).
pub fn resolve(raw: &ComposeFile, args: Option<&BuildArgs>) -> Result<Resolved, BuildError> {
    let vars = Vars::new(args);
    let mut resolved = Resolved::default();
    let Some(all) = services(&raw.doc) else {
        return Ok(resolved);
    };
    let mut required = Vec::new();
    for name in all.keys() {
        let service = shown(name);
        let mut out = Vec::new();
        let mut total = 0usize;
        let entries = effective_entries(&raw.doc, name);
        if entries.len() > MAX_BUILD_ARGS {
            return Err(refused(format!(
                "service {service} : {} arguments de build (extends compris), {MAX_BUILD_ARGS} au plus : retirez-en",
                entries.len()
            )));
        }
        for e in entries {
            if let Some(text) = &e.value
                && let Ok(t) = Template::parse(text)
            {
                required.extend(
                    t.refs()
                        .into_iter()
                        .filter(|r| r.op.is_required())
                        .map(|r| r.name),
                );
            }
            let Some((value, used)) = entry_value(&e, &vars, &service, &mut resolved.warnings)?
            else {
                continue;
            };
            if let Some(secret) = used
                .iter()
                .find(|u| vars.secret(u) && !vars.confirmed(&e.name, u))
            {
                return Err(unconfirmed(&e.name, &service, secret));
            }
            if let Some(why) = rules::build_arg_value_problem(&value) {
                return Err(refused(format!(
                    "argument de build {} (service {service}) : {why}",
                    e.name
                )));
            }
            if value.len() > MAX_BUILD_ARG_VALUE {
                return Err(refused(format!(
                    "argument de build {} (service {service}) : valeur trop longue ({MAX_BUILD_ARG_VALUE} octets au plus)",
                    e.name
                )));
            }
            total += e.name.len() + value.len();
            if total > MAX_BUILD_ARGS_BYTES {
                return Err(refused(format!(
                    "arguments de build du service {service} trop volumineux ({MAX_BUILD_ARGS_BYTES} octets au plus en tout)"
                )));
            }
            let arg = ValidatedArg::build_arg(&e.name, &value).map_err(|err| {
                refused(format!(
                    "argument de build {} (service {service}) : {err}",
                    e.name
                ))
            })?;
            out.push(arg);
        }
        if !out.is_empty() {
            resolved.by_service.insert(name.clone(), out);
        }
    }
    // Variables exigees par un argument seulement (ici renseignees, sinon
    // `resolve` aurait refuse) : repere pour `docker compose config`. Citees
    // ailleurs dans le fichier, ou lues par Compose et ses bibliotheques :
    // aucun repere (Compose echoue comme avant, sans valeur).
    required.sort();
    required.dedup();
    if !required.is_empty() {
        let outside = outside_args(&raw.doc);
        resolved.placeholders = required
            .into_iter()
            .filter(|r| rules::config_placeholder_allowed(r) && !mentions(&outside, r))
            .collect();
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_whole_names_only() {
        assert!(mentions("x ${API} y", "API"));
        assert!(mentions("$API/x", "API"));
        assert!(mentions("${API:-d}", "API"));
        assert!(!mentions("${API_URL}", "API"));
        assert!(!mentions("$APIX", "API"));
        assert!(!mentions("API", "API"));
    }
}
