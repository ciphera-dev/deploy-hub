//! Arguments de build Compose (`build.args`) : regles partagees entre
//! l'agent (qui les applique et passe les valeurs a BuildKit en
//! `--opt build-arg:NOM=VALEUR`) et l'apercu du plan de controle (qui les
//! annonce avant le premier deploiement).
//!
//! - Formes acceptees : table `NOM: valeur` et liste `NOM=valeur` ; `NOM`
//!   seul (ou `NOM: null`) prend la variable du projet de meme nom.
//! - [`MAX_BUILD_ARGS`] arguments au plus, noms de variable d'environnement,
//!   valeurs de [`MAX_BUILD_ARG_VALUE`] octets au plus, [`MAX_BUILD_ARGS_BYTES`]
//!   en tout.
//! - Noms reserves refuses ([`reserved_build_arg`]) : `BUILDKIT_*`
//!   (`BUILDKIT_SYNTAX` changerait le frontend et contournerait le controle
//!   de la directive `syntax` ; `BUILDKIT_CACHE_MOUNT_NS` est pose par
//!   Ciphera), `cache-key` (pose par Ciphera), `*_PROXY` (reseau du build),
//!   arguments de plateforme fixes par BuildKit.
//! - Valeurs : interpolation de Compose (`$$`, `$NOM`, `${NOM}`,
//!   `${NOM:-defaut}`, `${NOM-defaut}`, `${NOM:?}`, `${NOM?}`, `${NOM:+x}`,
//!   `${NOM+x}`), imbrication bornee a [`MAX_TEMPLATE_DEPTH`] ; un `$` seul
//!   est refuse (ecrire `$$`). Retour a la ligne et NUL refuses
//!   ([`build_arg_value_problem`]).

use serde_json::Value;

use super::Finding;

/// Arguments au plus par service.
pub const MAX_BUILD_ARGS: usize = 64;
/// Octets au plus d'une valeur (texte du fichier, puis valeur resolue).
pub const MAX_BUILD_ARG_VALUE: usize = 4096;
/// Octets au plus de toutes les valeurs d'un service (noms compris).
pub const MAX_BUILD_ARGS_BYTES: usize = 32 * 1024;
/// Octets au plus d'un nom d'argument.
pub const MAX_BUILD_ARG_NAME: usize = 128;
/// Imbrication au plus des defauts (`${A:-${B:-…}}`).
pub const MAX_TEMPLATE_DEPTH: usize = 4;

/// Arguments poses par BuildKit lui-meme (plateforme) : jamais remplaces.
const PLATFORM_ARGS: &[&str] = &[
    "TARGETPLATFORM",
    "TARGETOS",
    "TARGETARCH",
    "TARGETVARIANT",
    "BUILDPLATFORM",
    "BUILDOS",
    "BUILDARCH",
    "BUILDVARIANT",
];

/// Nom d'argument accepte : `[A-Za-z_][A-Za-z0-9_]*`, 128 octets au plus.
pub fn valid_build_arg_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=MAX_BUILD_ARG_NAME).contains(&b.len())
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// Raison du refus d'un nom reserve (casse indifferente), s'il l'est.
pub fn reserved_build_arg(name: &str) -> Option<&'static str> {
    let upper = name.to_ascii_uppercase();
    if upper.starts_with("BUILDKIT_") {
        Some(
            "lu par BuildKit (BUILDKIT_SYNTAX changerait le frontend du build, BUILDKIT_CACHE_MOUNT_NS est pose par Ciphera) : retirez-le",
        )
    } else if upper == "CACHE-KEY" || upper == "CACHE_KEY" {
        Some("pose par Ciphera (cle du cache du projet) : renommez-le")
    } else if upper.ends_with("_PROXY") {
        Some("reseau du build (proxy) : retirez-le")
    } else if PLATFORM_ARGS.contains(&upper.as_str()) {
        Some("fixe par BuildKit selon la plateforme : retirez-le")
    } else {
        None
    }
}

/// Valeur donnee a `docker compose config` pour une variable exigee
/// (`${NOM:?}`) par un argument de build seulement : jamais la vraie valeur,
/// qui ne va qu'a BuildKit.
pub const CONFIG_PLACEHOLDER: &str = "ciphera-build-arg";

/// `NOM` peut recevoir [`CONFIG_PLACEHOLDER`] dans l'environnement de
/// `docker compose config` : nom de variable, et jamais une variable lue par
/// Compose, Docker, BuildKit ou leurs bibliotheques (`PATH`, `HOME`, `LC_*`,
/// `COMPOSE_*`, `DOCKER_*`, `OTEL_*`, `*_PROXY`, `SSL_*`...).
pub fn config_placeholder_allowed(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "PATH",
        "HOME",
        "LANG",
        "LANGUAGE",
        "TMPDIR",
        "TMP",
        "TEMP",
        "SHELL",
        "USER",
        "LOGNAME",
        "PWD",
        "IFS",
        "TZ",
        "TERM",
        "HOSTALIASES",
        "LOCALDOMAIN",
        "RES_OPTIONS",
        "GCONV_PATH",
        "LOCPATH",
        "NLSPATH",
        "GODEBUG",
        "GOMAXPROCS",
        "GOGC",
        "GOMEMLIMIT",
        "GOTRACEBACK",
    ];
    const PREFIXES: &[&str] = &[
        "LC_",
        "LD_",
        "DYLD_",
        "MALLOC_",
        "COMPOSE_",
        "DOCKER_",
        "BUILDKIT_",
        "BUILDX_",
        "OTEL_",
        "XDG_",
        "SSL_",
        "GRPC_",
    ];
    let upper = name.to_ascii_uppercase();
    valid_build_arg_name(name)
        && !EXACT.contains(&upper.as_str())
        && !PREFIXES.iter().any(|p| upper.starts_with(p))
        && !upper.ends_with("_PROXY")
}

/// Caractere refuse dans une valeur d'argument (texte du fichier ou valeur
/// resolue) : `buildctl` lit chaque `--opt` comme une ligne CSV ; l'option
/// est toujours guillemetee (virgules et guillemets y restent du texte),
/// mais un retour a la ligne ou un NUL n'y ont pas leur place.
pub fn build_arg_value_problem(value: &str) -> Option<&'static str> {
    if value.contains('\0') {
        Some("caractere NUL : retirez-le")
    } else if value.contains(['\n', '\r']) {
        Some("valeur sur plusieurs lignes : une seule ligne attendue")
    } else {
        None
    }
}

/// Entree de `build.args`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildArgEntry {
    /// Suffixe d'emplacement sous `build.args` (`.NOM` ou `[i]`).
    pub suffix: String,
    pub name: String,
    /// Texte de la valeur ; `None` : `NOM` seul, valeur de la variable du
    /// projet de meme nom (aucune si elle n'existe pas).
    pub value: Option<String>,
}

/// Entrees lisibles de `build.args` (table ou liste) et constats de forme
/// (valeur non textuelle, entree de liste non textuelle). Les noms ne sont
/// pas controles ici (voir [`build_args`]).
pub fn build_arg_entries(value: &Value) -> (Vec<BuildArgEntry>, Vec<Finding>) {
    let mut entries = Vec::new();
    let mut findings = Vec::new();
    match value {
        Value::Null => {}
        Value::Object(map) => {
            for (name, v) in map {
                let suffix = format!(".{name}");
                let value = match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Null => None,
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    Value::Array(_) | Value::Object(_) => {
                        findings.push((suffix, "texte attendu".to_string()));
                        continue;
                    }
                };
                entries.push(BuildArgEntry {
                    suffix,
                    name: name.clone(),
                    value,
                });
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                let suffix = format!("[{i}]");
                let Value::String(s) = item else {
                    findings.push((suffix, "texte attendu".to_string()));
                    continue;
                };
                let (name, value) = match s.split_once('=') {
                    Some((n, v)) => (n.to_string(), Some(v.to_string())),
                    None => (s.clone(), None),
                };
                entries.push(BuildArgEntry {
                    suffix,
                    name,
                    value,
                });
            }
        }
        _ => findings.push((
            String::new(),
            "table NOM: valeur ou liste NOM=valeur attendue".to_string(),
        )),
    }
    (entries, findings)
}

/// Nom affichable dans un constat : 64 caracteres, sans controle.
fn shown(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(64).collect()
}

/// Politique de `build.args` : forme, nombre, noms, noms reserves, doublons,
/// longueurs ; `raw` (fichier du depot) : syntaxe des interpolations aussi
/// (la forme normalisee par Compose est deja interpolee).
pub fn build_args(value: &Value, raw: bool) -> Vec<Finding> {
    let count = match value {
        Value::Object(m) => m.len(),
        Value::Array(a) => a.len(),
        _ => 0,
    };
    if count > MAX_BUILD_ARGS {
        return vec![(
            String::new(),
            format!("{count} arguments de build : {MAX_BUILD_ARGS} au plus, retirez-en"),
        )];
    }
    let (entries, mut findings) = build_arg_entries(value);
    let mut seen = std::collections::HashSet::new();
    let mut total = 0usize;
    for e in &entries {
        total += e.name.len() + e.value.as_ref().map_or(0, String::len);
        let why = if !valid_build_arg_name(&e.name) {
            format!(
                "nom d'argument invalide « {} » : renommez-le (lettres, chiffres et _, sans chiffre en tete)",
                shown(&e.name)
            )
        } else if let Some(why) = reserved_build_arg(&e.name) {
            format!("argument reserve, {why}")
        } else if !seen.insert(e.name.as_str()) {
            "argument en double : retirez-le".to_string()
        } else if e
            .value
            .as_ref()
            .is_some_and(|v| v.len() > MAX_BUILD_ARG_VALUE)
        {
            format!("valeur trop longue ({MAX_BUILD_ARG_VALUE} octets au plus) : raccourcissez-la")
        } else if let Some(why) = e.value.as_deref().and_then(build_arg_value_problem) {
            why.to_string()
        } else if let (true, Some(v)) = (raw, &e.value)
            && let Err(TemplateError::Invalid(why)) = Template::parse(v)
        {
            format!("interpolation invalide ({why}) : corrigez-la (ecrivez $$ pour un $)")
        } else {
            continue;
        };
        findings.push((e.suffix.clone(), why));
    }
    if total > MAX_BUILD_ARGS_BYTES {
        findings.push((
            String::new(),
            format!("arguments de build trop volumineux ({MAX_BUILD_ARGS_BYTES} octets au plus en tout) : raccourcissez-les"),
        ));
    }
    findings
}

/// Operateur d'une reference `${NOM<op>…}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplateOp {
    /// `$NOM`, `${NOM}`.
    Plain,
    /// `${NOM:-defaut}` : defaut si absente ou vide.
    DefaultIfEmpty,
    /// `${NOM-defaut}` : defaut si absente.
    DefaultIfUnset,
    /// `${NOM:?message}` : erreur si absente ou vide.
    RequiredNonEmpty,
    /// `${NOM?message}` : erreur si absente.
    Required,
    /// `${NOM:+autre}` : `autre` si presente et non vide.
    AltIfNonEmpty,
    /// `${NOM+autre}` : `autre` si presente.
    AltIfSet,
}

impl TemplateOp {
    pub fn is_required(self) -> bool {
        matches!(self, Self::RequiredNonEmpty | Self::Required)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Text(String),
    Var {
        name: String,
        op: TemplateOp,
        /// Defaut ou alternative (interpole a son tour) ; vide sinon.
        arg: Vec<Node>,
    },
}

/// Valeur Compose lue (references et texte).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template(Vec<Node>);

/// Reference d'un [`Template`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateRef {
    pub name: String,
    pub op: TemplateOp,
}

/// Erreur de lecture ou d'evaluation d'une valeur.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError {
    /// Syntaxe refusee (raison).
    Invalid(&'static str),
    /// `${NOM:?}` ou `${NOM?}` sans valeur : le nom.
    Missing(String),
}

/// Resultat d'une evaluation : la valeur et les variables dont la valeur y
/// a ete recopiee (dans l'ordre, sans doublon).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interpolated {
    pub value: String,
    pub used: Vec<String>,
}

impl Template {
    /// Lit `s` (syntaxe de Compose).
    pub fn parse(s: &str) -> Result<Self, TemplateError> {
        let mut p = Parser {
            chars: s.chars().collect(),
            i: 0,
        };
        let nodes = p.seq(0, false)?;
        Ok(Self(nodes))
    }

    /// Aucune reference : texte seul (apres `$$` -> `$`).
    pub fn is_literal(&self) -> bool {
        self.0.iter().all(|n| matches!(n, Node::Text(_)))
    }

    /// Une seule reference, sans texte autour (`${X}`, `${X:-${Y}}`...).
    pub fn is_single_reference(&self) -> bool {
        matches!(self.0.as_slice(), [Node::Var { .. }])
    }

    /// References, defauts imbriques compris (ordre de lecture).
    pub fn refs(&self) -> Vec<TemplateRef> {
        fn walk(nodes: &[Node], out: &mut Vec<TemplateRef>) {
            for n in nodes {
                if let Node::Var { name, op, arg } = n {
                    out.push(TemplateRef {
                        name: name.clone(),
                        op: *op,
                    });
                    walk(arg, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.0, &mut out);
        out
    }

    /// Valeur, avec `lookup` pour les variables (`None` : absente).
    pub fn eval<'a, F>(&self, mut lookup: F) -> Result<Interpolated, TemplateError>
    where
        F: FnMut(&str) -> Option<&'a str>,
    {
        let mut out = Interpolated {
            value: String::new(),
            used: Vec::new(),
        };
        eval_nodes(&self.0, &mut lookup, &mut out)?;
        Ok(out)
    }
}

fn eval_nodes<'a, F>(
    nodes: &[Node],
    lookup: &mut F,
    out: &mut Interpolated,
) -> Result<(), TemplateError>
where
    F: FnMut(&str) -> Option<&'a str>,
{
    for n in nodes {
        let (name, op, arg) = match n {
            Node::Text(t) => {
                out.value.push_str(t);
                continue;
            }
            Node::Var { name, op, arg } => (name, *op, arg),
        };
        let v = lookup(name);
        let set_non_empty = v.is_some_and(|v| !v.is_empty());
        let copy = match op {
            TemplateOp::Plain => v,
            TemplateOp::DefaultIfEmpty if set_non_empty => v,
            TemplateOp::DefaultIfUnset if v.is_some() => v,
            TemplateOp::DefaultIfEmpty | TemplateOp::DefaultIfUnset => {
                eval_nodes(arg, lookup, out)?;
                None
            }
            TemplateOp::RequiredNonEmpty if set_non_empty => v,
            TemplateOp::Required if v.is_some() => v,
            TemplateOp::RequiredNonEmpty | TemplateOp::Required => {
                return Err(TemplateError::Missing(name.clone()));
            }
            TemplateOp::AltIfNonEmpty | TemplateOp::AltIfSet => {
                let on = if op == TemplateOp::AltIfSet {
                    v.is_some()
                } else {
                    set_non_empty
                };
                if on {
                    eval_nodes(arg, lookup, out)?;
                }
                None
            }
        };
        if let Some(v) = copy {
            out.value.push_str(v);
            if !out.used.iter().any(|u| u == name) {
                out.used.push(name.clone());
            }
        }
    }
    Ok(())
}

struct Parser {
    chars: Vec<char>,
    i: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.i += 1;
        }
        c
    }

    /// `[A-Za-z_][A-Za-z0-9_]*`, vide si le premier caractere ne convient pas.
    fn name(&mut self) -> String {
        let mut name = String::new();
        if let Some(c) = self.peek()
            && (c.is_ascii_alphabetic() || c == '_')
        {
            while let Some(c) = self.peek()
                && (c.is_ascii_alphanumeric() || c == '_')
            {
                name.push(c);
                self.i += 1;
            }
        }
        name
    }

    /// Suite de texte et de references ; `nested` : s'arrete avant `}`.
    fn seq(&mut self, depth: usize, nested: bool) -> Result<Vec<Node>, TemplateError> {
        let mut out = Vec::new();
        let mut text = String::new();
        while let Some(c) = self.peek() {
            if nested && c == '}' {
                break;
            }
            self.i += 1;
            if c != '$' {
                text.push(c);
                continue;
            }
            match self.peek() {
                Some('$') => {
                    self.i += 1;
                    text.push('$');
                }
                Some('{') => {
                    self.i += 1;
                    if !text.is_empty() {
                        out.push(Node::Text(std::mem::take(&mut text)));
                    }
                    out.push(self.braced(depth + 1)?);
                }
                _ => {
                    let name = self.name();
                    if name.is_empty() {
                        return Err(TemplateError::Invalid("« $ » seul"));
                    }
                    if !text.is_empty() {
                        out.push(Node::Text(std::mem::take(&mut text)));
                    }
                    out.push(Node::Var {
                        name,
                        op: TemplateOp::Plain,
                        arg: Vec::new(),
                    });
                }
            }
        }
        if !text.is_empty() {
            out.push(Node::Text(text));
        }
        Ok(out)
    }

    /// `${...}`, apres l'accolade ouvrante.
    fn braced(&mut self, depth: usize) -> Result<Node, TemplateError> {
        if depth > MAX_TEMPLATE_DEPTH {
            return Err(TemplateError::Invalid("interpolations trop imbriquees"));
        }
        let name = self.name();
        if name.is_empty() {
            return Err(TemplateError::Invalid(
                "nom de variable attendu apres « ${ »",
            ));
        }
        let unterminated = TemplateError::Invalid("« } » manquante");
        let op = match self.bump() {
            Some('}') => {
                return Ok(Node::Var {
                    name,
                    op: TemplateOp::Plain,
                    arg: Vec::new(),
                });
            }
            Some(':') => match self.bump() {
                Some('-') => TemplateOp::DefaultIfEmpty,
                Some('?') => TemplateOp::RequiredNonEmpty,
                Some('+') => TemplateOp::AltIfNonEmpty,
                None => return Err(unterminated),
                Some(_) => return Err(TemplateError::Invalid("operateur inconnu")),
            },
            Some('-') => TemplateOp::DefaultIfUnset,
            Some('?') => TemplateOp::Required,
            Some('+') => TemplateOp::AltIfSet,
            None => return Err(unterminated),
            Some(_) => return Err(TemplateError::Invalid("operateur inconnu")),
        };
        let arg = self.seq(depth, true)?;
        if self.bump() != Some('}') {
            return Err(unterminated);
        }
        Ok(Node::Var { name, op, arg })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn eval(s: &str, vars: &[(&str, &str)]) -> Result<Interpolated, TemplateError> {
        Template::parse(s)?.eval(|n| vars.iter().find(|(k, _)| *k == n).map(|(_, v)| *v))
    }

    #[test]
    fn names_and_reserved() {
        assert!(valid_build_arg_name("NEXT_PUBLIC_SITE_URL"));
        assert!(valid_build_arg_name("_x1"));
        assert!(!valid_build_arg_name("1X"));
        assert!(!valid_build_arg_name("A-B"));
        assert!(!valid_build_arg_name("A B"));
        assert!(!valid_build_arg_name(""));
        assert!(!valid_build_arg_name(&"A".repeat(129)));
        for n in [
            "BUILDKIT_SYNTAX",
            "buildkit_syntax",
            "BUILDKIT_CACHE_MOUNT_NS",
            "BUILDKIT_INLINE_CACHE",
            "HTTP_PROXY",
            "https_proxy",
            "NO_PROXY",
            "ALL_PROXY",
            "cache-key",
            "TARGETPLATFORM",
            "BUILDARCH",
        ] {
            assert!(reserved_build_arg(n).is_some(), "{n}");
        }
        for n in [
            "NEXT_PUBLIC_SITE_URL",
            "VITE_API_URL",
            "PROXY_URL",
            "NODE_ENV",
        ] {
            assert!(reserved_build_arg(n).is_none(), "{n}");
        }
        // Repere de `docker compose config` : jamais une variable que
        // Compose ou ses bibliotheques lisent.
        assert!(config_placeholder_allowed("PUBLIC_API_URL"));
        for n in [
            "PATH",
            "HOME",
            "LC_ALL",
            "LC_CTYPE",
            "LANG",
            "TMPDIR",
            "COMPOSE_PROFILES",
            "DOCKER_HOST",
            "docker_host",
            "BUILDKIT_HOST",
            "BUILDX_BUILDER",
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "XDG_CONFIG_HOME",
            "HTTPS_PROXY",
            "SSL_CERT_FILE",
            "1X",
        ] {
            assert!(!config_placeholder_allowed(n), "{n}");
        }
    }

    #[test]
    fn entries_of_both_forms() {
        let (e, f) = build_arg_entries(&json!({"A": "x", "B": null, "C": 3, "D": true}));
        assert!(f.is_empty(), "{f:?}");
        assert_eq!(
            e,
            [
                BuildArgEntry {
                    suffix: ".A".into(),
                    name: "A".into(),
                    value: Some("x".into())
                },
                BuildArgEntry {
                    suffix: ".B".into(),
                    name: "B".into(),
                    value: None
                },
                BuildArgEntry {
                    suffix: ".C".into(),
                    name: "C".into(),
                    value: Some("3".into())
                },
                BuildArgEntry {
                    suffix: ".D".into(),
                    name: "D".into(),
                    value: Some("true".into())
                },
            ]
        );
        let (e, f) = build_arg_entries(&json!(["A=x=y", "B", "C=", 4]));
        assert_eq!(f, [("[3]".to_string(), "texte attendu".to_string())]);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].suffix, "[0]");
        assert_eq!(e[0].value.as_deref(), Some("x=y"));
        assert_eq!(e[1].value, None);
        assert_eq!(e[2].value.as_deref(), Some(""));
        let (_, f) = build_arg_entries(&json!({"A": {"x": 1}}));
        assert_eq!(f[0].0, ".A");
        let (e, f) = build_arg_entries(&json!(null));
        assert!(e.is_empty() && f.is_empty());
        let (_, f) = build_arg_entries(&json!(3));
        assert_eq!(f[0].0, "");
    }

    fn suffixes(f: &[Finding]) -> Vec<&str> {
        let mut s: Vec<&str> = f.iter().map(|(s, _)| s.as_str()).collect();
        s.sort_unstable();
        s
    }

    #[test]
    fn policy_bounds_names_and_values() {
        assert!(build_args(&json!({"NEXT_PUBLIC_SITE_URL": "${NEXT_PUBLIC_SITE_URL:-https://example.com}", "V": "${V:-}"}), true).is_empty());
        assert!(build_args(&json!(["A=1", "B"]), true).is_empty());
        let f = build_args(
            &json!({"BUILDKIT_SYNTAX": "x", "HTTP_PROXY": "y", "a-b": "z", "OK": "$1"}),
            true,
        );
        assert_eq!(
            suffixes(&f),
            [".BUILDKIT_SYNTAX", ".HTTP_PROXY", ".OK", ".a-b"]
        );
        // La forme normalisee n'est pas relue comme une interpolation.
        assert!(build_args(&json!({"OK": "$1"}), false).is_empty());
        let f = build_args(&json!(["A=1", "A=2"]), true);
        assert_eq!(suffixes(&f), ["[1]"]);
        let many: serde_json::Map<String, Value> = (0..=MAX_BUILD_ARGS)
            .map(|i| (format!("A{i}"), json!("x")))
            .collect();
        let f = build_args(&Value::Object(many), true);
        assert_eq!(suffixes(&f), [""], "{f:?}");
        let f = build_args(&json!({"A": "x".repeat(MAX_BUILD_ARG_VALUE + 1)}), true);
        assert_eq!(suffixes(&f), [".A"]);
        let big: serde_json::Map<String, Value> = (0..10)
            .map(|i| (format!("A{i}"), json!("x".repeat(4000))))
            .collect();
        let f = build_args(&Value::Object(big), true);
        assert_eq!(suffixes(&f), [""], "{f:?}");
        // Retour a la ligne et NUL refuses (texte du fichier ou forme
        // normalisee) ; virgule et guillemet acceptes (option guillemetee).
        for raw in [true, false] {
            let f = build_args(
                &json!({"A": "a\nb", "B": "a\r\nb", "C": "a\u{0}b", "D": "1,build-arg:X=\"y\""}),
                raw,
            );
            assert_eq!(suffixes(&f), [".A", ".B", ".C"], "{f:?}");
            assert!(
                f.iter()
                    .all(|(_, why)| why.contains("une seule ligne") || why.contains("NUL")),
                "{f:?}"
            );
        }
        assert_eq!(build_arg_value_problem("a,b\"c=d"), None);
        assert!(build_arg_value_problem("a\nb").is_some());
        assert!(build_arg_value_problem("a\rb").is_some());
        assert!(build_arg_value_problem("a\0b").is_some());
        for (_, reason) in build_args(&json!({"BUILDKIT_SYNTAX": "x", "a-b": 1}), true) {
            assert!(
                reason.contains("retirez") || reason.contains("renommez"),
                "{reason}"
            );
        }
    }

    #[test]
    fn templates_follow_compose() {
        let v = |s: &str, vars: &[(&str, &str)]| eval(s, vars).unwrap().value;
        assert_eq!(v("plain", &[]), "plain");
        assert_eq!(v("a$$b", &[]), "a$b");
        assert_eq!(v("${X}", &[("X", "1")]), "1");
        assert_eq!(v("$X/y", &[("X", "1")]), "1/y");
        assert_eq!(v("${X}", &[]), "");
        assert_eq!(v("${X:-https://example.com}", &[]), "https://example.com");
        assert_eq!(v("${X:-d}", &[("X", "")]), "d");
        assert_eq!(v("${X-d}", &[("X", "")]), "");
        assert_eq!(v("${X-d}", &[]), "d");
        assert_eq!(v("${X:-}", &[]), "");
        assert_eq!(v("${X:+on}", &[("X", "1")]), "on");
        assert_eq!(v("${X:+on}", &[("X", "")]), "");
        assert_eq!(v("${X+on}", &[("X", "")]), "on");
        assert_eq!(v("${X:-${Y:-z}}", &[]), "z");
        assert_eq!(v("${X:-${Y:-z}}", &[("Y", "y")]), "y");
        assert_eq!(
            v("https://${H}/p", &[("H", "example.com")]),
            "https://example.com/p"
        );
        assert_eq!(v("${X:?absent}", &[("X", "1")]), "1");
        assert_eq!(
            eval("${X:?absent}", &[]),
            Err(TemplateError::Missing("X".into()))
        );
        assert_eq!(
            eval("${X:?}", &[("X", "")]),
            Err(TemplateError::Missing("X".into()))
        );
        assert_eq!(v("${X?}", &[("X", "")]), "");
        assert_eq!(eval("${X?}", &[]), Err(TemplateError::Missing("X".into())));
        let used = eval(
            "${A:-${B}}-${C:+x}-$D",
            &[("B", "b"), ("C", "c"), ("D", "d")],
        )
        .unwrap();
        assert_eq!(used.value, "b-x-d");
        assert_eq!(used.used, ["B", "D"]);
        for bad in [
            "$",
            "a$1",
            "${",
            "${X",
            "${1X}",
            "${X:x}",
            "${X:-${Y}",
            "${}",
        ] {
            assert!(
                matches!(Template::parse(bad), Err(TemplateError::Invalid(_))),
                "{bad}"
            );
        }
        let deep = "${A:-${B:-${C:-${D:-${E:-${F}}}}}}";
        assert!(Template::parse(deep).is_err());
        assert!(Template::parse("${A:-${B:-${C:-${D:-x}}}}").is_ok());
        let t = Template::parse("${A:-${B}}x${C:?}").unwrap();
        assert!(!t.is_literal());
        assert!(Template::parse("a$$b").unwrap().is_literal());
        assert_eq!(
            t.refs(),
            [
                TemplateRef {
                    name: "A".into(),
                    op: TemplateOp::DefaultIfEmpty
                },
                TemplateRef {
                    name: "B".into(),
                    op: TemplateOp::Plain
                },
                TemplateRef {
                    name: "C".into(),
                    op: TemplateOp::RequiredNonEmpty
                },
            ]
        );
    }
}
