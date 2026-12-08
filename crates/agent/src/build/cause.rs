//! Cause reelle d'un echec de build : quand la derniere ligne de l'outil
//! n'est qu'une enveloppe generique de BuildKit (`failed to solve`,
//! `did not complete successfully`...), les lignes utiles de l'etape en
//! echec sont cherchees plus haut dans la fin de la sortie (`OutputTail`),
//! par regles fixes et bornees. Les lignes recues ici sont deja masquees et
//! nettoyees (`local::clean_line`) : ce module ne fait que choisir.

use std::collections::VecDeque;

/// Octets gardes au plus de la fin de la sortie d'erreur d'un outil : une
/// ligne de journal maximale (`MAX_LOG_LINE`). BuildKit ecrit la sortie de
/// l'etape en echec (lignes `#N`) juste avant son message final : la cause
/// est dans les dernieres centaines de lignes. Sa recopie dans le bloc
/// `------` n'est pas lue : ses lignes n'ont pas de prefixe d'etape.
pub(super) const TAIL_MAX_BYTES: usize = 64 * 1024;
/// Lignes gardees au plus (lignes courtes : la borne en octets n'agit pas).
pub(super) const TAIL_MAX_LINES: usize = 1000;
/// Lignes utiles rendues au plus.
pub(super) const MAX_USEFUL_LINES: usize = 3;

/// Fin bornee de la sortie d'erreur d'un outil : les dernieres lignes
/// significatives, telles que lues (non masquees : le masquage se fait au
/// moment de construire la cause, avant tout choix).
#[derive(Debug, Default)]
pub(super) struct OutputTail {
    lines: VecDeque<String>,
    bytes: usize,
}

impl OutputTail {
    /// Ajoute `line` ; les plus anciennes sortent au-dela des bornes (la
    /// derniere reste toujours, meme plus longue que `TAIL_MAX_BYTES`).
    pub(super) fn push(&mut self, line: String) {
        self.bytes += line.len();
        self.lines.push_back(line);
        while self.lines.len() > 1
            && (self.bytes > TAIL_MAX_BYTES || self.lines.len() > TAIL_MAX_LINES)
        {
            if let Some(old) = self.lines.pop_front() {
                self.bytes -= old.len();
            }
        }
    }

    /// Derniere ligne significative.
    #[cfg(test)]
    pub(super) fn last(&self) -> Option<&str> {
        self.lines.back().map(String::as_str)
    }

    #[cfg(test)]
    pub(super) fn lines(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(String::as_str)
    }

    pub(super) fn into_lines(self) -> Vec<String> {
        self.lines.into()
    }
}

/// Ligne finale qui n'est qu'une enveloppe generique de BuildKit ou de
/// buildctl : elle nomme la commande, pas la raison.
pub(super) fn is_wrapper(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("failed to solve")
        || l.contains("did not complete successfully")
        || l.contains("executor failed running")
        || (l.contains("process \"") && l.contains("exit code"))
}

/// Ligne d'etape de BuildKit (`--progress plain`) : `#N reste`.
fn step_of(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('#')?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    if digits == 0 {
        return None;
    }
    let (n, rest) = rest.split_at(digits);
    Some((n, rest.strip_prefix(' ')?))
}

/// Retire l'horodatage d'une ligne de journal d'etape (`0.843 `, `22.05 `).
fn strip_timestamp(text: &str) -> &str {
    let Some((head, rest)) = text.split_once(' ') else {
        return text;
    };
    let mut parts = head.splitn(2, '.');
    let int_ok = parts
        .next()
        .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let frac_ok = parts
        .next()
        .is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    if int_ok && frac_ok { rest } else { text }
}

/// Lignes a examiner : celles de l'etape en echec (`#N ERROR`) ; sans etape
/// en echec connue, toutes les lignes hors etapes (ou toutes, si la sortie
/// n'a pas d'etapes).
fn candidates(lines: &[Line]) -> Vec<&str> {
    let failed = lines
        .iter()
        .filter(|l| l.text.starts_with("ERROR"))
        .filter_map(|l| l.step.as_deref())
        .next_back();
    let mut out = Vec::new();
    for line in lines {
        let text = line.text.as_str();
        match line.step.as_deref() {
            // En-tete d'etape (`[2/5] RUN ...`) : la commande, pas sa sortie.
            Some(n) if Some(n) == failed && !text.starts_with('[') => {
                out.push(strip_timestamp(text));
            }
            Some(_) => {}
            None if failed.is_none() => out.push(text),
            None => {}
        }
    }
    out
}

/// Ligne de la fin de sortie prete au choix : numero d'etape BuildKit
/// (`#N`, lu sur la ligne brute) et texte masque puis nettoye.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Line {
    pub(super) step: Option<String>,
    pub(super) text: String,
}

/// Numero d'etape BuildKit (`#N `) et reste de la ligne ; sans prefixe :
/// `None` et la ligne entiere.
pub(super) fn split_step(raw: &str) -> (Option<&str>, &str) {
    match step_of(raw) {
        Some((n, rest)) => (Some(n), rest),
        None => (None, raw),
    }
}

/// Reste d'une ligne d'erreur de npm (10 et plus : `npm error`, 6 a 9 :
/// `npm ERR!`).
fn npm_rest(text: &str) -> Option<&str> {
    text.strip_prefix("npm error")
        .or_else(|| text.strip_prefix("npm ERR!"))
        .filter(|r| r.is_empty() || r.starts_with(' '))
        .map(str::trim)
}

/// Lignes sans information pour l'utilisateur, meme si elles ressemblent a
/// une erreur.
fn noise(text: &str) -> bool {
    const NOISE: &[&str] = &[
        "A complete log of this run can be found in",
        "Run \"npm help",
        "go: downloading ",
        "go: finding ",
        "go: extracting ",
    ];
    if NOISE.iter().any(|n| text.contains(n)) {
        return true;
    }
    // `npm error code EUSAGE`, `errno` : codes repris par la ligne suivante.
    npm_rest(text).is_some_and(|r| {
        !r.chars().any(char::is_alphanumeric) || r.starts_with("code ") || r.starts_with("errno ")
    })
}

/// Rang d'une ligne : 0 = erreur d'un outil connu, 1 = repli (`error:`
/// n'importe ou), `None` = rien d'utile.
fn rank(text: &str) -> Option<u8> {
    if noise(text) || is_wrapper(text) || !text.chars().any(char::is_alphanumeric) {
        return None;
    }
    let specific = npm_rest(text).is_some()
        || text.contains("ERR_PNPM_")
        || text.starts_with("error ")
        || text.starts_with("ERROR:")
        || text.starts_with("error[")
        || text.starts_with("error:")
        || text.starts_with("go: ")
        || text.starts_with("E: ")
        || text.contains("COPY failed")
        || text.contains("\": not found");
    if specific {
        Some(0)
    } else if text.to_ascii_lowercase().contains("error:") {
        Some(1)
    } else {
        None
    }
}

/// Lignes de l'aide d'usage de npm (`npm ci` mal employe) : la description
/// de la commande avant `Usage:`, puis tout le bloc qui suit.
fn npm_usage(lines: &[&str]) -> Vec<bool> {
    let mut skip = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        if npm_rest(line) != Some("Usage:") {
            continue;
        }
        let mut j = i;
        while j > 0 && npm_rest(lines[j - 1]).is_some_and(str::is_empty) {
            j -= 1;
        }
        if j > 0 && npm_rest(lines[j - 1]).is_some() {
            skip[j - 1] = true;
        }
        for (k, l) in lines.iter().enumerate().skip(i) {
            if npm_rest(l).is_none() {
                break;
            }
            skip[k] = true;
        }
    }
    skip
}

/// Lignes utiles (au plus `MAX_USEFUL_LINES`, dans l'ordre, sans doublon)
/// de l'etape en echec, ou vide si aucune regle ne s'applique.
pub(super) fn useful_lines(lines: &[Line]) -> Vec<String> {
    let lines: Vec<&str> = candidates(lines).into_iter().map(str::trim_end).collect();
    let usage = npm_usage(&lines);
    let mut ranked: Vec<(u8, &str)> = Vec::new();
    let mut traceback = false;
    for (line, skip) in lines.iter().zip(usage) {
        let text = line.trim();
        if skip || text.is_empty() {
            continue;
        }
        if text == "Traceback (most recent call last):" {
            traceback = true;
            continue;
        }
        if traceback {
            // Cadres de la trace : en retrait ; la premiere ligne sans
            // retrait est l'exception.
            if line.starts_with(char::is_whitespace) {
                continue;
            }
            traceback = false;
            ranked.push((0, text));
            continue;
        }
        if let Some(r) = rank(text) {
            ranked.push((r, text));
        }
    }
    let best = ranked.iter().map(|(r, _)| *r).min();
    let mut out: Vec<String> = Vec::new();
    for (_, text) in ranked.into_iter().filter(|(r, _)| Some(*r) == best) {
        if out.len() == MAX_USEFUL_LINES {
            break;
        }
        if !out.iter().any(|o| o == text) {
            out.push(text.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fin de sortie construite comme en production : lignes significatives
    /// seules (`local::significant`), bornees (`OutputTail`).
    fn fixture(text: &str) -> Vec<String> {
        let mut tail = OutputTail::default();
        for line in text.lines() {
            if super::super::local::significant(line) {
                tail.push(line.to_string());
            }
        }
        tail.into_lines()
    }

    /// Lignes brutes sans masque ni sequence : etape lue sur la ligne brute.
    fn useful(lines: &[String]) -> Vec<String> {
        let lines: Vec<Line> = lines
            .iter()
            .map(|l| {
                let (step, text) = split_step(l);
                Line {
                    step: step.map(str::to_string),
                    text: text.to_string(),
                }
            })
            .collect();
        useful_lines(&lines)
    }

    /// I1 : une seule ligne `Missing:` (cas courant) : l'aide d'usage de
    /// npm ne remonte jamais, meme si les delimiteurs du bloc `------`
    /// arrivaient dans la fin de sortie.
    #[test]
    fn npm_usage_never_comes_up_with_a_single_missing_line() {
        let text: String = NPM
            .lines()
            .filter(|l| !l.contains("Invalid: lock file"))
            .map(|l| format!("{l}\n"))
            .collect();
        let want = [
            "npm error `npm ci` can only install packages when your package.json and package-lock.json or npm-shrinkwrap.json are in sync. Please update your lock file with `npm install` before continuing.",
            "npm error Missing: zod@3.23.8 from lock file",
        ];
        assert_eq!(useful(&fixture(&text)), want);
        let raw: Vec<String> = text.lines().map(str::to_string).collect();
        assert_eq!(useful(&raw), want);
    }

    const NPM: &str = include_str!("../../tests/fixtures/build-failures/npm-ci-lock.log");
    const PIP: &str = include_str!("../../tests/fixtures/build-failures/pip-install.log");
    const CARGO: &str = include_str!("../../tests/fixtures/build-failures/cargo-build.log");
    const COPY: &str = include_str!("../../tests/fixtures/build-failures/copy-missing.log");
    const APT: &str = include_str!("../../tests/fixtures/build-failures/apt-install.log");
    const NONE: &str = include_str!("../../tests/fixtures/build-failures/no-useful-line.log");

    #[test]
    fn generic_buildkit_wrappers_are_recognised() {
        for line in [
            "error: failed to solve: process \"/bin/sh -c npm ci\" did not complete successfully: exit code: 1",
            "ERROR: failed to solve: process \"/bin/sh -c make\" did not complete successfully: exit code: 2",
            "failed to solve: executor failed running [/bin/sh -c npm ci]: exit code: 1",
            "error: executor failed running [/bin/sh -c yarn]: runc did not terminate sucessfully",
            "#8 ERROR: process \"/bin/sh -c npm ci\" did not complete successfully: exit code: 1",
        ] {
            assert!(is_wrapper(line), "{line}");
        }
        for line in [
            "required variable POSTGRES_PASSWORD is missing a value",
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
            "npm error Missing: zod@3.23.8 from lock file",
        ] {
            assert!(!is_wrapper(line), "{line}");
        }
    }

    #[test]
    fn npm_ci_lock_mismatch_gives_the_npm_cause() {
        let got = useful(&fixture(NPM));
        assert_eq!(
            got,
            [
                "npm error `npm ci` can only install packages when your package.json and package-lock.json or npm-shrinkwrap.json are in sync. Please update your lock file with `npm install` before continuing.",
                "npm error Missing: zod@3.23.8 from lock file",
                "npm error Invalid: lock file's express@4.18.2 does not satisfy express@4.21.1",
            ]
        );
    }

    #[test]
    fn pip_failure_gives_the_pip_errors() {
        assert_eq!(
            useful(&fixture(PIP)),
            [
                "ERROR: Could not find a version that satisfies the requirement djangoo==5.1 (from versions: none)",
                "ERROR: No matching distribution found for djangoo==5.1",
            ]
        );
    }

    #[test]
    fn cargo_failure_gives_the_compiler_errors() {
        assert_eq!(
            useful(&fixture(CARGO)),
            [
                "error[E0425]: cannot find value `config` in this scope",
                "error: could not compile `app` (bin \"app\") due to 1 previous error",
            ]
        );
    }

    #[test]
    fn missing_copy_source_is_named() {
        assert_eq!(
            useful(&fixture(COPY)),
            [
                "ERROR: failed to calculate checksum of ref 6f1c0e3a-5b8e-4f0e-9d1c-7a2b3c4d5e6f::q8wz3n2k1x0v9b8c7d6e5f4g3: \"/config/settings.json\": not found"
            ]
        );
        // Forme des anciennes versions de Docker.
        let old = fixture(
            "#7 [3/3] COPY dist/ /usr/share/nginx/html\n\
             #7 ERROR: COPY failed: file not found in build context or excluded by .dockerignore: stat dist/: file does not exist\n\
             error: failed to solve: executor failed running [COPY dist/ /usr/share/nginx/html]: exit code: 1",
        );
        assert_eq!(
            useful(&old),
            [
                "ERROR: COPY failed: file not found in build context or excluded by .dockerignore: stat dist/: file does not exist"
            ]
        );
    }

    #[test]
    fn apt_failure_gives_the_apt_error() {
        assert_eq!(
            useful(&fixture(APT)),
            ["E: Unable to locate package postgresql-clientt"]
        );
    }

    #[test]
    fn output_without_useful_line_gives_nothing() {
        assert!(useful(&fixture(NONE)).is_empty());
        assert!(useful(&[]).is_empty());
    }

    /// Lignes d'une autre etape (en parallele, reussie) : jamais choisies
    /// quand l'etape en echec est connue.
    #[test]
    fn lines_of_the_failing_step_win() {
        let out = fixture(
            "#9 [web 3/4] RUN npm run lint || true\n\
             #9 1.1 error: Unexpected console statement (no-console)\n\
             #10 [api 4/5] RUN go build ./...\n\
             #10 0.2 go: downloading github.com/lib/pq v1.10.9\n\
             #10 3.4 go: github.com/acme/missing@v1.2.3: reading https://proxy.golang.org/github.com/acme/missing/@v/v1.2.3.mod: 404 Not Found\n\
             #9 DONE 1.3s\n\
             #10 ERROR: process \"/bin/sh -c go build ./...\" did not complete successfully: exit code: 1\n\
             error: failed to solve: process \"/bin/sh -c go build ./...\" did not complete successfully: exit code: 1",
        );
        assert_eq!(
            useful(&out),
            [
                "go: github.com/acme/missing@v1.2.3: reading https://proxy.golang.org/github.com/acme/missing/@v/v1.2.3.mod: 404 Not Found"
            ]
        );
    }

    #[test]
    fn package_managers_and_tracebacks() {
        let step = |body: &str| {
            let mut v = vec!["#5 [2/2] RUN x".to_string()];
            v.extend(body.lines().map(|l| format!("#5 0.5 {l}")));
            v.push(
                "#5 ERROR: process \"/bin/sh -c x\" did not complete successfully: exit code: 1"
                    .into(),
            );
            v.push("error: failed to solve: process \"/bin/sh -c x\" did not complete successfully: exit code: 1".into());
            v
        };
        // npm 6 a 9.
        assert_eq!(
            useful(&step(
                "npm ERR! code ERESOLVE\nnpm ERR! ERESOLVE unable to resolve dependency tree\nnpm ERR! A complete log of this run can be found in:"
            )),
            ["npm ERR! ERESOLVE unable to resolve dependency tree"]
        );
        // pnpm.
        assert_eq!(
            useful(&step(
                " ERR_PNPM_OUTDATED_LOCKFILE  Cannot install with \"frozen-lockfile\" because pnpm-lock.yaml is not up to date with package.json"
            )),
            [
                "ERR_PNPM_OUTDATED_LOCKFILE  Cannot install with \"frozen-lockfile\" because pnpm-lock.yaml is not up to date with package.json"
            ]
        );
        // yarn 1.
        assert_eq!(
            useful(&step(
                "yarn install v1.22.22\ninfo No lockfile found.\nerror Couldn't find package \"left-padd\" on the \"npm\" registry.\ninfo Visit https://yarnpkg.com/en/docs/cli/install for documentation about this command."
            )),
            ["error Couldn't find package \"left-padd\" on the \"npm\" registry."]
        );
        // apk.
        assert_eq!(
            useful(&step(
                "fetch https://dl-cdn.alpinelinux.org/alpine/v3.20/main/x86_64/APKINDEX.tar.gz\nERROR: unable to select packages:\n  libfoo (no such package):"
            )),
            ["ERROR: unable to select packages:"]
        );
        // Python : derniere ligne de la trace.
        assert_eq!(
            useful(&step(
                "Traceback (most recent call last):\n  File \"/app/manage.py\", line 3, in <module>\n    import django\nModuleNotFoundError: No module named 'django'"
            )),
            ["ModuleNotFoundError: No module named 'django'"]
        );
        // Repli : `error:` n'importe ou dans la ligne.
        assert_eq!(
            useful(&step(
                "vite v5.4.10 building for production...\n[vite]: Rollup failed to resolve import \"lodash\"\nBuild error: Could not resolve entry module \"index.html\"."
            )),
            ["Build error: Could not resolve entry module \"index.html\"."]
        );
    }

    /// Au plus `MAX_USEFUL_LINES`, sans doublon (bloc `------` de BuildKit
    /// qui recopie les dernieres lignes de l'etape).
    #[test]
    fn useful_lines_are_bounded_and_deduplicated() {
        let mut out = vec!["#5 [2/2] RUN make".to_string()];
        for i in 0..10 {
            out.push(format!("#5 1.{i} error: probleme {i}"));
        }
        out.push(
            "#5 ERROR: process \"/bin/sh -c make\" did not complete successfully: exit code: 2"
                .into(),
        );
        out.push("------".into());
        out.push(" > [2/2] RUN make:".into());
        out.push("1.0 error: probleme 0".into());
        out.push("------".into());
        out.push("error: failed to solve: process \"/bin/sh -c make\" did not complete successfully: exit code: 2".into());
        assert_eq!(
            useful(&out),
            [
                "error: probleme 0",
                "error: probleme 1",
                "error: probleme 2"
            ]
        );
    }

    /// Sortie sans etapes BuildKit (autre outil) : toutes les lignes comptent.
    #[test]
    fn plain_output_is_searched_whole() {
        let out = fixture(
            "Step 1/4 : FROM python:3.13\nE: Unable to locate package foo\nexecutor failed running [/bin/sh -c apt-get install foo]: exit code: 100",
        );
        assert_eq!(useful(&out), ["E: Unable to locate package foo"]);
    }

    #[test]
    fn tail_is_bounded_in_lines_and_bytes() {
        let mut tail = OutputTail::default();
        for i in 0..(TAIL_MAX_LINES + 50) {
            tail.push(format!("ligne {i}"));
        }
        assert_eq!(tail.lines().count(), TAIL_MAX_LINES);
        assert_eq!(tail.lines().next(), Some("ligne 50"));
        assert_eq!(
            tail.last(),
            Some(&*format!("ligne {}", TAIL_MAX_LINES + 49))
        );
        let mut tail = OutputTail::default();
        for _ in 0..10 {
            tail.push("x".repeat(20 * 1024));
        }
        assert!(tail.lines().map(str::len).sum::<usize>() <= TAIL_MAX_BYTES);
        assert_eq!(tail.lines().count(), 3);
        // Une ligne plus longue que la borne : la derniere reste.
        tail.push("y".repeat(TAIL_MAX_BYTES + 1));
        assert_eq!(tail.lines().count(), 1);
        assert_eq!(tail.last().map(str::len), Some(TAIL_MAX_BYTES + 1));
    }
}
