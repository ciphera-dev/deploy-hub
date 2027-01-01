//! Indices de format des secrets lus dans le depot (assistant « Nouveau
//! projet », tache C9) : `.env.example` (commentaires et consignes comme
//! `openssl rand -hex 32`) et quelques fichiers de schema d'environnement
//! (`src/env.ts`, `env.mjs`, `config/*.ts`, `settings.py`, `config.py`…).
//!
//! # Contenu hostile
//! - Regles fixes, sans modele : un texte du depot ne fait que produire des
//!   faits types ([`Fact`]) parmi une liste fermee ; il n'est jamais recopie,
//!   ni suivi comme une consigne.
//! - Nombres de 6 chiffres au plus ; un nombre nul ou de plus de
//!   [`MAX_HINT_NUMBER`] est ignore (indice absurde).
//! - Indices contradictoires (deux genres, deux longueurs exactes, minimum
//!   au-dessus du maximum…) : aucun indice, format par defaut.
//! - Fichiers choisis dans l'arbre du commit par nom seulement
//!   ([`hint_paths`]), [`MAX_HINT_FILES`] au plus, [`MAX_HINT_FILE_BYTES`]
//!   chacun et [`MAX_HINT_TOTAL_BYTES`] en tout ; jamais `.env` ni un autre
//!   fichier `.env.*` que les modeles.

use std::collections::HashSet;

use api_types::projects::{GenerateSpec, SecretFormat};

/// Fichiers lus au plus pour les indices (en plus de `.env.example` a cote
/// du fichier Compose, deja lu par l'analyse).
pub const MAX_HINT_FILES: usize = 6;
/// Taille au plus d'un fichier lu pour les indices.
pub const MAX_HINT_FILE_BYTES: u64 = 64 * 1024;
/// Taille au plus de tous les fichiers lus pour les indices.
pub const MAX_HINT_TOTAL_BYTES: u64 = 256 * 1024;
/// Plus grand nombre retenu dans un indice (au-dela : absurde, ignore).
pub const MAX_HINT_NUMBER: u32 = 512;
/// Faits retenus au plus par fichier.
pub const MAX_FACTS: usize = 512;

/// Fait lu dans un fichier pour une variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fact {
    /// Alphabet attendu.
    Kind(SecretFormat),
    /// Octets aleatoires (`openssl rand -hex 32`, `randomBytes(32)`…).
    Bytes(u32),
    /// Caracteres au moins (`.min(32)`, `min_length=32`, `len(x) >= 32`).
    MinChars(u32),
    /// Caracteres au plus (`.max(64)`).
    MaxChars(u32),
    /// Caracteres exactement (`.length(64)`, « 32 characters »).
    ExactChars(u32),
}

/// Faits d'un fichier du depot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileHints {
    /// Chemin dans le depot (affiche, nettoye par l'appelant).
    pub path: String,
    pub facts: Vec<(String, Fact)>,
}

/// Modeles de fichier d'environnement lus pour les indices (jamais `.env`
/// ni `.env.local`…).
const ENV_TEMPLATES: &[&str] = &[".env.example", ".env.sample", ".env.template"];

/// `path` est un modele de fichier d'environnement (`.env.example`…).
pub fn is_env_template(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    ENV_TEMPLATES.contains(&name)
}

/// Lignes de commentaire au plus rattachees a la cle qui les suit.
const MAX_COMMENT_LINES: usize = 6;
/// Caracteres au plus lus apres un nom dans un schema (une declaration).
const MAX_STATEMENT: usize = 512;
/// Caracteres au plus lus dans `len(...)`.
const MAX_LEN_ARG: usize = 200;

/// Nombre en tete de `s` (espaces sautes) : 6 chiffres au plus, ni nul ni
/// au-dela de [`MAX_HINT_NUMBER`] (sinon `None`, indice absurde).
fn number(s: &str) -> Option<u32> {
    let s = s.trim_start();
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 6 {
        return None;
    }
    let n: u32 = s[..digits].parse().ok()?;
    (1..=MAX_HINT_NUMBER).contains(&n).then_some(n)
}

fn push(out: &mut Vec<Fact>, fact: Fact) {
    if !out.contains(&fact) {
        out.push(fact);
    }
}

/// Faits d'un commentaire ou d'une consigne en texte libre (minuscules).
fn text_facts(text: &str, out: &mut Vec<Fact>) {
    let t = text.to_ascii_lowercase();
    for (pattern, kind) in [
        ("rand -hex", SecretFormat::Hex),
        ("rand -base64", SecretFormat::Base64),
    ] {
        if let Some(i) = t.find(pattern) {
            push(out, Fact::Kind(kind));
            if let Some(n) = number(&t[i + pattern.len()..]) {
                push(out, Fact::Bytes(n));
            }
        }
    }
    if let Some(i) = t.find("randombytes(")
        && let Some(n) = number(&t[i + "randombytes(".len()..])
    {
        push(out, Fact::Bytes(n));
    }
    for (pattern, kind) in [
        ("token_hex(", SecretFormat::Hex),
        ("token_urlsafe(", SecretFormat::Base64url),
    ] {
        if let Some(i) = t.find(pattern) {
            push(out, Fact::Kind(kind));
            if let Some(n) = number(&t[i + pattern.len()..]) {
                push(out, Fact::Bytes(n));
            }
        }
    }
    // Genre nomme par un mot (`hex`, `base64url`, `uuid`…).
    for word in t.split(|c: char| !c.is_ascii_alphanumeric()) {
        let kind = match word {
            "hex" | "hexadecimal" => SecretFormat::Hex,
            "base64" => SecretFormat::Base64,
            "base64url" => SecretFormat::Base64url,
            "uuid" | "guid" => SecretFormat::Uuid,
            "alphanumeric" | "alphanumerique" => SecretFormat::Alnum,
            _ => continue,
        };
        push(out, Fact::Kind(kind));
    }
    // « 32 characters », « at least 40 chars », « 32-byte ».
    let b = t.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() || (i > 0 && b[i - 1].is_ascii_alphanumeric()) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let plus = t[i..].trim_start().starts_with('+');
        let rest = t[i..].trim_start_matches([' ', '-', '+']);
        let mut from = start.saturating_sub(16);
        while !t.is_char_boundary(from) {
            from += 1;
        }
        let before = &t[from..start];
        let n = number(&t[start..i]);
        if rest.starts_with("char") || rest.starts_with("caract") {
            let after = rest
                .split_once(|c: char| !c.is_alphabetic())
                .map_or("", |(_, a)| a)
                .trim_start();
            let at_least = plus
                || ["least", "min", "minimum", "au moins", ">="]
                    .iter()
                    .any(|w| before.contains(w))
                || ["+", "or more", "ou plus", "minimum", "min"]
                    .iter()
                    .any(|w| after.starts_with(w));
            if let Some(n) = n {
                push(
                    out,
                    if at_least {
                        Fact::MinChars(n)
                    } else {
                        Fact::ExactChars(n)
                    },
                );
            }
        } else if (rest.starts_with("byte") || rest.starts_with("octet"))
            && let Some(n) = n
        {
            push(out, Fact::Bytes(n));
        }
    }
}

/// Ligne `CLE=reste` (ou `export CLE=reste`) d'un modele de fichier
/// d'environnement, deja sans blancs autour ; `None` pour un commentaire ou
/// une ligne sans `=`. La cle n'est pas validee.
fn template_line(line: &str) -> Option<(&str, &str)> {
    if line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export ").unwrap_or(line);
    let (key, rest) = line.split_once('=')?;
    Some((key.trim(), rest))
}

/// Entrees `CLE=valeur` d'un modele de fichier d'environnement
/// (`.env.example`…), dans l'ordre du fichier ; cles non validees. La valeur
/// est un texte du depot : l'appelant n'en tire que des faits.
pub fn template_entries(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|l| template_line(l.trim()))
}

/// Faits de `.env.example` : consignes des commentaires qui precedent une
/// cle et du texte qui la suit sur sa ligne.
pub fn env_example_facts(text: &str) -> Vec<(String, Fact)> {
    let mut out: Vec<(String, Fact)> = Vec::new();
    let mut comments: Vec<&str> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            comments.clear();
            continue;
        }
        if let Some(c) = line.strip_prefix('#') {
            if comments.len() == MAX_COMMENT_LINES {
                comments.remove(0);
            }
            comments.push(c);
            continue;
        }
        let Some((key, rest)) = template_line(line) else {
            comments.clear();
            continue;
        };
        let mut facts = Vec::new();
        if valid_name(key) {
            for c in &comments {
                text_facts(c, &mut facts);
            }
            text_facts(rest, &mut facts);
        }
        comments.clear();
        for f in facts {
            if out.len() == MAX_FACTS {
                return out;
            }
            out.push((key.to_string(), f));
        }
    }
    out
}

/// Nom de variable ou d'identifiant (`[A-Za-z_][A-Za-z0-9_]{0,127}`).
fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=128).contains(&b.len())
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn ident_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Texte d'une declaration apres `:` ou `=`, jusqu'a la virgule, au
/// point-virgule ou a la fin de ligne de meme profondeur (une ligne qui
/// commence par `.` continue la chaine), [`MAX_STATEMENT`] caracteres au
/// plus.
fn statement(s: &str) -> &str {
    let b = s.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < b.len() && i < MAX_STATEMENT {
        match b[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            b',' | b';' if depth == 0 => break,
            b'\n' if depth == 0 => {
                let next = s[i + 1..].trim_start();
                if !next.starts_with('.') {
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    // Coupe sur une frontiere de caractere.
    let mut end = i.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Faits zod (`.min(32)`, `.length(64)`, `.max(64)`, `.uuid()`,
/// `.base64()`) et pydantic (`min_length=32`, `max_length=64`) d'une
/// declaration.
fn statement_facts(stmt: &str, out: &mut Vec<Fact>) {
    for (pattern, make) in [
        (".min(", Fact::MinChars as fn(u32) -> Fact),
        (".length(", Fact::ExactChars),
        (".max(", Fact::MaxChars),
        ("min_length=", Fact::MinChars),
        ("max_length=", Fact::MaxChars),
    ] {
        for (i, _) in stmt.match_indices(pattern) {
            if let Some(n) = number(&stmt[i + pattern.len()..]) {
                push(out, make(n));
            }
        }
    }
    for (pattern, kind) in [
        (".uuid(", SecretFormat::Uuid),
        (".base64url(", SecretFormat::Base64url),
        (".base64(", SecretFormat::Base64),
        (".hex(", SecretFormat::Hex),
    ] {
        if stmt.contains(pattern) {
            push(out, Fact::Kind(kind));
        }
    }
}

/// Fait d'une comparaison de longueur : `>= 32`, `> 31`, `< 32` (refus si
/// plus court), `== 64`.
fn comparison(s: &str) -> Option<Fact> {
    let s = s.trim_start();
    let (op, rest) = ["===", "!==", ">=", "<=", "==", "!=", ">", "<"]
        .iter()
        .find_map(|op| s.strip_prefix(op).map(|r| (*op, r)))?;
    let n = number(rest)?;
    Some(match op {
        ">=" | "<" => Fact::MinChars(n),
        ">" | "<=" => Fact::MinChars(n.checked_add(1)?.min(MAX_HINT_NUMBER)),
        _ => Fact::ExactChars(n),
    })
}

/// Dernier identifiant d'un texte (`os.environ["SECRET_KEY"]` ->
/// `SECRET_KEY`).
fn last_ident(s: &str) -> Option<&str> {
    s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .rfind(|w| valid_name(w))
}

/// Faits d'un fichier de schema (TypeScript/JavaScript avec zod, Python
/// avec pydantic ou des controles `len(...)`).
pub fn schema_facts(text: &str) -> Vec<(String, Fact)> {
    fn add(name: &str, facts: Vec<Fact>, out: &mut Vec<(String, Fact)>) {
        for f in facts {
            if out.len() < MAX_FACTS {
                out.push((name.to_string(), f));
            }
        }
    }
    let mut out: Vec<(String, Fact)> = Vec::new();
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() && out.len() < MAX_FACTS {
        if !(b[i].is_ascii_alphabetic() || b[i] == b'_') || (i > 0 && ident_byte(b[i - 1])) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && ident_byte(b[i]) {
            i += 1;
        }
        let name = &text[start..i];
        let mut j = i;
        if j < b.len() && matches!(b[j], b'"' | b'\'') {
            j += 1;
        }
        while j < b.len() && matches!(b[j], b' ' | b'\t') {
            j += 1;
        }
        // `len(...)` : la variable comparee est le dernier identifiant.
        if name == "len" && j < b.len() && b[j] == b'(' {
            let inner = &text[j + 1..];
            if let Some(close) = inner.bytes().take(MAX_LEN_ARG).position(|c| c == b')')
                && let Some(var) = last_ident(&inner[..close])
                && let Some(f) = comparison(&inner[close + 1..])
            {
                add(var, vec![f], &mut out);
            }
            continue;
        }
        // `NOM.length < 32` (JavaScript).
        if let Some(rest) = text[i..].strip_prefix(".length")
            && !rest.starts_with('(')
            && let Some(f) = comparison(rest)
        {
            add(name, vec![f], &mut out);
            continue;
        }
        if !valid_name(name) || j >= b.len() {
            continue;
        }
        let after = &text[j..];
        let body = if let Some(r) = after.strip_prefix(':') {
            (!r.starts_with(':')).then_some(r)
        } else if let Some(r) = after.strip_prefix('=') {
            (!r.starts_with(['=', '>'])).then_some(r)
        } else {
            None
        };
        if let Some(body) = body {
            let mut facts = Vec::new();
            statement_facts(statement(body), &mut facts);
            add(name, facts, &mut out);
        }
    }
    out
}

/// Schemas d'environnement connus (TypeScript, JavaScript, Python).
const SCHEMA_FILES: &[&str] = &[
    "src/env.ts",
    "src/env.mjs",
    "src/env.js",
    "env.ts",
    "env.mjs",
    "env.js",
    "src/env/server.ts",
    "src/env/server.mjs",
    "src/lib/env.ts",
    "src/config/env.ts",
    "config/env.ts",
    "src/config.ts",
];
const PYTHON_FILES: &[&str] = &["settings.py", "config.py", "app/config.py", "src/config.py"];

fn in_dir(dir: &str, rel: &str) -> String {
    match (dir.is_empty(), rel.is_empty()) {
        (true, _) => rel.to_string(),
        (false, true) => dir.to_string(),
        (false, false) => format!("{dir}/{rel}"),
    }
}

/// Fichiers a lire pour les indices, presents dans `tree`, a cote du
/// fichier Compose puis a la racine ; [`MAX_HINT_FILES`] au plus, jamais
/// `.env.example` a cote du fichier Compose (deja lu).
pub fn hint_paths(tree: &HashSet<String>, compose_path: &str) -> Vec<String> {
    let dir = compose_path.rsplit_once('/').map_or("", |(d, _)| d);
    let bases: Vec<&str> = if dir.is_empty() {
        vec![""]
    } else {
        vec![dir, ""]
    };
    let already = in_dir(dir, ".env.example");
    let mut out: Vec<String> = Vec::new();
    let take = |p: String, out: &mut Vec<String>| {
        if out.len() < MAX_HINT_FILES
            && p != already
            && tree.contains(&p)
            && !out.contains(&p)
            && shared::validate::path(&p).is_ok()
        {
            out.push(p);
        }
    };
    // Fichiers d'un dossier, un niveau, par nom.
    let level = |base: &str, sub: &str, ok: &dyn Fn(&str) -> bool| -> Vec<String> {
        let prefix = in_dir(base, sub);
        let mut found: Vec<String> = tree
            .iter()
            .filter(|p| {
                p.strip_prefix(&prefix)
                    .and_then(|r| r.strip_prefix('/').or(prefix.is_empty().then_some(r)))
                    .is_some_and(ok)
            })
            .cloned()
            .collect();
        found.sort();
        found.truncate(MAX_HINT_FILES);
        found
    };
    for base in &bases {
        for t in ENV_TEMPLATES {
            take(in_dir(base, t), &mut out);
        }
    }
    for base in &bases {
        for s in SCHEMA_FILES {
            take(in_dir(base, s), &mut out);
        }
    }
    for base in &bases {
        let ts = |r: &str| !r.contains('/') && r.ends_with(".ts") && !r.ends_with(".d.ts");
        for p in level(base, "config", &ts) {
            take(p, &mut out);
        }
    }
    for base in &bases {
        for s in PYTHON_FILES {
            take(in_dir(base, s), &mut out);
        }
        // Django : `<projet>/settings.py`.
        let django = |r: &str| {
            r.split_once('/')
                .is_some_and(|(d, f)| !d.is_empty() && !d.contains('/') && f == "settings.py")
        };
        for p in level(base, "", &django) {
            take(p, &mut out);
        }
    }
    out
}

/// Fichiers lus par l'analyse hors Compose (`env-analysis`), presents dans
/// `tree` : le Dockerfile, puis les modeles d'environnement a cote de lui et
/// a la racine ; [`MAX_HINT_FILES`] au plus, jamais `.env` ni un autre
/// fichier du depot.
pub fn env_analysis_paths(tree: &HashSet<String>, dockerfile: &str) -> Vec<String> {
    let dir = dockerfile.rsplit_once('/').map_or("", |(d, _)| d);
    let mut candidates = vec![dockerfile.to_string()];
    for base in if dir.is_empty() {
        vec![""]
    } else {
        vec![dir, ""]
    } {
        for t in ENV_TEMPLATES {
            candidates.push(in_dir(base, t));
        }
    }
    let mut out: Vec<String> = Vec::new();
    for p in candidates {
        if out.len() < MAX_HINT_FILES
            && tree.contains(&p)
            && !out.contains(&p)
            && shared::validate::path(&p).is_ok()
        {
            out.push(p);
        }
    }
    out
}

/// Format a proposer pour `name` : les faits de tous les fichiers (nom
/// compare sans tenir compte de la casse), sinon `default`. Renvoie aussi le
/// fichier d'ou vient l'indice.
pub fn resolve(
    name: &str,
    files: &[FileHints],
    default: GenerateSpec,
) -> (GenerateSpec, Option<String>) {
    let mut facts: Vec<Fact> = Vec::new();
    let mut from: Option<&str> = None;
    for file in files {
        for (n, fact) in &file.facts {
            if n.eq_ignore_ascii_case(name) {
                push(&mut facts, *fact);
                from.get_or_insert(file.path.as_str());
            }
        }
    }
    if facts.is_empty() {
        return (default, None);
    }
    // Dernier garde-fou : jamais un format que la creation refuserait.
    match spec_of(&facts, default).filter(|s| crate::domain::secret_gen::check(*s).is_ok()) {
        Some(spec) => (spec, from.map(str::to_string)),
        None => (default, None),
    }
}

/// Caracteres d'une valeur de genre `kind` et de longueur `n`.
fn chars(kind: SecretFormat, n: u32) -> u32 {
    crate::domain::secret_gen::chars(GenerateSpec {
        kind,
        length: u16::try_from(n).unwrap_or(u16::MAX),
    })
}

/// Format qui respecte tous les faits, ou `None` (contradiction, ou format
/// hors des bornes de generation).
fn spec_of(facts: &[Fact], default: GenerateSpec) -> Option<GenerateSpec> {
    use crate::domain::secret_gen::{MAX_LENGTH, MIN_LENGTH, UUID_LENGTH};
    let (min_len, max_len) = (u32::from(MIN_LENGTH), u32::from(MAX_LENGTH));
    let mut kind: Option<SecretFormat> = None;
    let mut bytes: Option<u32> = None;
    let mut exact: Option<u32> = None;
    let mut min = 0u32;
    let mut max: Option<u32> = None;
    for f in facts {
        match *f {
            Fact::Kind(k) if kind.is_some_and(|x| x != k) => return None,
            Fact::Kind(k) => kind = Some(k),
            Fact::Bytes(n) if bytes.is_some_and(|x| x != n) => return None,
            Fact::Bytes(n) => bytes = Some(n),
            Fact::ExactChars(n) if exact.is_some_and(|x| x != n) => return None,
            Fact::ExactChars(n) => exact = Some(n),
            Fact::MinChars(n) => min = min.max(n),
            Fact::MaxChars(n) => max = Some(max.map_or(n, |m| m.min(n))),
        }
    }
    if max.is_some_and(|m| min > m) {
        return None;
    }
    if let Some(e) = exact
        && (e < min || max.is_some_and(|m| e > m))
    {
        return None;
    }
    let fits = |c: u32| c >= min && max.is_none_or(|m| c <= m) && exact.is_none_or(|e| c == e);
    let spec = |kind, n: u32| -> Option<GenerateSpec> {
        Some(GenerateSpec {
            kind,
            length: u16::try_from(n).ok()?,
        })
    };
    let Some(kind) = kind.or_else(|| exact.map(|_| SecretFormat::Alnum)) else {
        // Sans genre ni longueur exacte : le genre par defaut, allonge ou
        // raccourci pour respecter les bornes.
        return sized(default.kind, bytes, u32::from(default.length), &fits)
            .and_then(|n| spec(default.kind, n));
    };
    if kind == SecretFormat::Uuid {
        return (fits(36) && bytes.is_none()).then_some(GenerateSpec {
            kind,
            length: UUID_LENGTH,
        });
    }
    if let Some(e) = exact {
        if bytes.is_some() {
            // Octets et longueur exacte : il faut qu'ils concordent, dans les
            // bornes de generation (sinon la creation serait refusee).
            let n = bytes?;
            return ((min_len..=max_len).contains(&n) && chars(kind, n) == e)
                .then(|| spec(kind, n))
                .flatten();
        }
        // Le plus d'octets possible pour cette longueur.
        return (min_len..=max_len)
            .rev()
            .find(|n| chars(kind, *n) == e)
            .and_then(|n| spec(kind, n));
    }
    let start = if kind == default.kind {
        u32::from(default.length)
    } else {
        u32::from(crate::domain::secret_gen::DEFAULT_LENGTH)
    };
    sized(kind, bytes, start, &fits).and_then(|n| spec(kind, n))
}

/// Longueur pour `kind` : `bytes` s'il est donne (releve au plancher), qui
/// doit alors respecter les bornes ; sinon `start`, allonge jusqu'au minimum
/// ou raccourci jusqu'au maximum.
fn sized(
    kind: SecretFormat,
    bytes: Option<u32>,
    start: u32,
    fits: &dyn Fn(u32) -> bool,
) -> Option<u32> {
    use crate::domain::secret_gen::{MAX_LENGTH, MIN_LENGTH};
    let (lo, hi) = (u32::from(MIN_LENGTH), u32::from(MAX_LENGTH));
    if let Some(b) = bytes {
        let n = b.clamp(lo, hi);
        return fits(chars(kind, n)).then_some(n);
    }
    if fits(chars(kind, start)) {
        return Some(start);
    }
    // Plus long d'abord (plus sur), puis plus court.
    (start..=hi)
        .find(|n| fits(chars(kind, *n)))
        .or_else(|| (lo..start).rev().find(|n| fits(chars(kind, *n))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_analysis_reads_the_dockerfile_and_templates_only() {
        let tree: HashSet<String> = [
            "api/Dockerfile",
            "api/.env.example",
            "api/.env",
            ".env.sample",
            ".env.template",
            ".env.local",
            ".env",
            "Dockerfile",
        ]
        .iter()
        .map(|p| p.to_string())
        .collect();
        assert_eq!(
            env_analysis_paths(&tree, "api/Dockerfile"),
            [
                "api/Dockerfile",
                "api/.env.example",
                ".env.sample",
                ".env.template"
            ]
        );
        assert_eq!(
            env_analysis_paths(&tree, "Dockerfile"),
            ["Dockerfile", ".env.sample", ".env.template"]
        );
        // Dockerfile absent de l'arbre : les modeles seuls.
        assert_eq!(
            env_analysis_paths(&tree, "web/Dockerfile"),
            [".env.sample", ".env.template"]
        );
        let entries: Vec<(&str, &str)> =
            template_entries("# c\nexport A=1\n  B = x=y \nnope\n").collect();
        assert_eq!(entries, [("A", "1"), ("B", " x=y")]);
    }

    fn spec(kind: SecretFormat, length: u16) -> GenerateSpec {
        GenerateSpec { kind, length }
    }

    const B64URL: GenerateSpec = GenerateSpec {
        kind: SecretFormat::Base64url,
        length: 32,
    };
    const ALNUM: GenerateSpec = GenerateSpec {
        kind: SecretFormat::Alnum,
        length: 32,
    };

    fn file(path: &str, facts: Vec<(String, Fact)>) -> Vec<FileHints> {
        vec![FileHints {
            path: path.into(),
            facts,
        }]
    }

    fn of(facts: &[(String, Fact)], name: &str) -> Vec<Fact> {
        facts
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, f)| *f)
            .collect()
    }

    const ENV_EXAMPLE: &str = "\
# Auth
# Generate with: openssl rand -hex 32
AUTH_SECRET=
JWT_SECRET=xxxxxxxx # openssl rand -base64 32

# 48 characters
SESSION_KEY=
# at least 40 chars
COOKIE_SECRET=

INSTANCE_ID= # uuid
NODE_ENV=production
TOKEN_SALT=\"node -e \\\"console.log(require('crypto').randomBytes(24).toString('base64url'))\\\"\"
API_SIGNING_KEY= # python -c 'import secrets; print(secrets.token_hex(20))'
";

    #[test]
    fn env_example_comments_give_facts() {
        let facts = env_example_facts(ENV_EXAMPLE);
        assert_eq!(
            of(&facts, "AUTH_SECRET"),
            [Fact::Kind(SecretFormat::Hex), Fact::Bytes(32)]
        );
        assert_eq!(
            of(&facts, "JWT_SECRET"),
            [Fact::Kind(SecretFormat::Base64), Fact::Bytes(32)]
        );
        assert_eq!(of(&facts, "SESSION_KEY"), [Fact::ExactChars(48)]);
        assert_eq!(of(&facts, "COOKIE_SECRET"), [Fact::MinChars(40)]);
        assert_eq!(of(&facts, "INSTANCE_ID"), [Fact::Kind(SecretFormat::Uuid)]);
        assert!(of(&facts, "NODE_ENV").is_empty());
        assert_eq!(
            of(&facts, "TOKEN_SALT"),
            [Fact::Bytes(24), Fact::Kind(SecretFormat::Base64url)]
        );
        assert_eq!(
            of(&facts, "API_SIGNING_KEY"),
            [Fact::Kind(SecretFormat::Hex), Fact::Bytes(20)]
        );
        // Une ligne vide coupe le lien entre un commentaire et la cle.
        let facts = env_example_facts("# openssl rand -hex 32\n\nA_SECRET=\n");
        assert!(facts.is_empty(), "{facts:?}");
    }

    #[test]
    fn schema_lengths_are_read() {
        let ts = r#"
import { z } from "zod";
export const env = createEnv({
  server: {
    AUTH_SECRET: z.string().min(32),
    ENCRYPTION_KEY: z
      .string()
      .length(64),
    DATABASE_URL: z.string().url(),
    INSTANCE_ID: z.string().uuid(),
    SHORT: z.string().max(40), NEXT: z.string().min(20),
  },
});
if (process.env.JWT_SECRET.length < 48) throw new Error("x");
"#;
        let facts = schema_facts(ts);
        assert_eq!(of(&facts, "AUTH_SECRET"), [Fact::MinChars(32)]);
        assert_eq!(of(&facts, "ENCRYPTION_KEY"), [Fact::ExactChars(64)]);
        assert!(of(&facts, "DATABASE_URL").is_empty());
        assert_eq!(of(&facts, "INSTANCE_ID"), [Fact::Kind(SecretFormat::Uuid)]);
        // Un champ ne prend pas les indices du suivant.
        assert_eq!(of(&facts, "SHORT"), [Fact::MaxChars(40)]);
        assert_eq!(of(&facts, "NEXT"), [Fact::MinChars(20)]);
        assert_eq!(of(&facts, "JWT_SECRET"), [Fact::MinChars(48)]);

        let py = r#"
class Settings(BaseSettings):
    secret_key: SecretStr = Field(..., min_length=50)
    api_token: str = Field(max_length=64)

SIGNING_KEY = os.environ["SIGNING_KEY"]
if len(SIGNING_KEY) < 32:
    raise ValueError("trop court")
assert len(os.environ["SESSION_SECRET"]) >= 40
"#;
        let facts = schema_facts(py);
        assert_eq!(of(&facts, "secret_key"), [Fact::MinChars(50)]);
        assert_eq!(of(&facts, "api_token"), [Fact::MaxChars(64)]);
        assert_eq!(of(&facts, "SIGNING_KEY"), [Fact::MinChars(32)]);
        assert_eq!(of(&facts, "SESSION_SECRET"), [Fact::MinChars(40)]);
    }

    #[test]
    fn absurd_numbers_are_ignored() {
        let facts = env_example_facts(
            "# openssl rand -hex 100000\nA_SECRET=\n# 0 characters\nB_SECRET=\n# 513 chars\nC_SECRET=\n",
        );
        assert!(
            of(&facts, "A_SECRET")
                .iter()
                .all(|f| !matches!(f, Fact::Bytes(_)))
        );
        assert!(of(&facts, "B_SECRET").is_empty());
        assert!(of(&facts, "C_SECRET").is_empty());
        let facts = schema_facts("A_SECRET: z.string().min(99999999999999999999),\n");
        assert!(of(&facts, "A_SECRET").is_empty());
    }

    #[test]
    fn hints_resolve_to_a_spec() {
        let f = |facts: Vec<Fact>| -> Vec<FileHints> {
            file(
                ".env.example",
                facts.into_iter().map(|x| ("S".to_string(), x)).collect(),
            )
        };
        // Sans indice : le defaut, sans source.
        assert_eq!(resolve("S", &[], B64URL), (B64URL, None));
        // openssl rand -hex 32.
        assert_eq!(
            resolve(
                "S",
                &f(vec![Fact::Kind(SecretFormat::Hex), Fact::Bytes(32)]),
                B64URL
            ),
            (spec(SecretFormat::Hex, 32), Some(".env.example".into()))
        );
        // Nom compare sans la casse (pydantic).
        assert_eq!(
            resolve(
                "s",
                &f(vec![Fact::Kind(SecretFormat::Base64), Fact::Bytes(48)]),
                B64URL
            )
            .0,
            spec(SecretFormat::Base64, 48)
        );
        // min(64) : base64url assez long.
        assert_eq!(
            resolve("S", &f(vec![Fact::MinChars(64)]), B64URL).0,
            spec(SecretFormat::Base64url, 48)
        );
        // min(20) : le defaut suffit deja.
        assert_eq!(resolve("S", &f(vec![Fact::MinChars(20)]), B64URL).0, B64URL);
        // length(64) sans genre : alphanumerique de 64 caracteres.
        assert_eq!(
            resolve("S", &f(vec![Fact::ExactChars(64)]), B64URL).0,
            spec(SecretFormat::Alnum, 64)
        );
        // length(64) et hex : 32 octets.
        assert_eq!(
            resolve(
                "S",
                &f(vec![Fact::ExactChars(64), Fact::Kind(SecretFormat::Hex)]),
                B64URL
            )
            .0,
            spec(SecretFormat::Hex, 32)
        );
        // max(40) : 30 octets base64url (40 caracteres).
        assert_eq!(
            resolve("S", &f(vec![Fact::MaxChars(40)]), B64URL).0,
            spec(SecretFormat::Base64url, 30)
        );
        // UUID.
        assert_eq!(
            resolve("S", &f(vec![Fact::Kind(SecretFormat::Uuid)]), B64URL).0,
            spec(SecretFormat::Uuid, 16)
        );
        // Mot de passe : min(40) en alphanumerique.
        assert_eq!(
            resolve("S", &f(vec![Fact::MinChars(40)]), ALNUM).0,
            spec(SecretFormat::Alnum, 40)
        );
        // Octets sous le plancher : releves a 16.
        assert_eq!(
            resolve(
                "S",
                &f(vec![Fact::Kind(SecretFormat::Hex), Fact::Bytes(8)]),
                B64URL
            )
            .0,
            spec(SecretFormat::Hex, 16)
        );
    }

    #[test]
    fn conflicting_or_impossible_hints_give_the_default() {
        let f = |facts: Vec<Fact>| -> Vec<FileHints> {
            file(
                "src/env.ts",
                facts.into_iter().map(|x| ("S".to_string(), x)).collect(),
            )
        };
        for facts in [
            vec![
                Fact::Kind(SecretFormat::Hex),
                Fact::Kind(SecretFormat::Base64),
            ],
            vec![Fact::ExactChars(32), Fact::ExactChars(64)],
            vec![Fact::MinChars(64), Fact::MaxChars(32)],
            vec![Fact::ExactChars(30), Fact::MinChars(40)],
            vec![Fact::Bytes(32), Fact::Bytes(16)],
            // Trop court pour etre sur.
            vec![Fact::ExactChars(8)],
            vec![Fact::MaxChars(10)],
            // Hex de longueur impaire.
            vec![Fact::Kind(SecretFormat::Hex), Fact::ExactChars(33)],
            // UUID d'une autre longueur.
            vec![Fact::Kind(SecretFormat::Uuid), Fact::ExactChars(64)],
            // Au-dela de 256 octets (500 caracteres base64 : 375 octets).
            vec![Fact::MinChars(500), Fact::Kind(SecretFormat::Base64)],
            // Octets et longueur exacte qui concordent, mais hors bornes
            // (`openssl rand -base64 300`, 400 caracteres ; 300 octets).
            vec![
                Fact::Kind(SecretFormat::Base64),
                Fact::Bytes(300),
                Fact::ExactChars(400),
            ],
            vec![Fact::Bytes(300), Fact::ExactChars(300)],
            vec![Fact::Bytes(8), Fact::ExactChars(8)],
        ] {
            assert_eq!(
                resolve("S", &f(facts.clone()), B64URL),
                (B64URL, None),
                "{facts:?}"
            );
        }
        // Deux fichiers qui se contredisent : defaut aussi.
        let mut two = f(vec![Fact::Kind(SecretFormat::Hex)]);
        two.push(FileHints {
            path: ".env.sample".into(),
            facts: vec![("S".into(), Fact::Kind(SecretFormat::Uuid))],
        });
        assert_eq!(resolve("S", &two, B64URL), (B64URL, None));
    }

    #[test]
    fn hint_files_are_chosen_by_name_and_bounded() {
        let tree: HashSet<String> = [
            ".env",
            ".env.local",
            ".env.example",
            ".env.sample",
            "deploy/.env.example",
            "deploy/compose.yml",
            "src/env.ts",
            "env.mjs",
            "config/app.ts",
            "config/db.ts",
            "config/secrets.ts",
            "config/zz.ts",
            "config/nested/deep.ts",
            "settings.py",
            "mysite/settings.py",
            "config.py",
            "README.md",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let paths = hint_paths(&tree, "deploy/compose.yml");
        assert!(paths.len() <= MAX_HINT_FILES, "{paths:?}");
        assert_eq!(paths.len(), MAX_HINT_FILES);
        // Jamais .env, ni .env.local, ni le .env.example deja lu.
        for p in &paths {
            assert!(
                p != ".env" && p != ".env.local" && p != "deploy/.env.example",
                "{p}"
            );
            assert!(tree.contains(p), "{p}");
        }
        // Modeles d'abord, puis schemas.
        assert_eq!(&paths[..3], [".env.example", ".env.sample", "src/env.ts"]);
        let small: HashSet<String> = [
            "compose.yaml",
            "settings.py",
            "config/zz.ts",
            "config/nested/deep.ts",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(
            hint_paths(&small, "compose.yaml"),
            ["config/zz.ts", "settings.py"]
        );
    }
}
