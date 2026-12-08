//! `BuildBackend` de production : outils lances en sous-processus (sans
//! shell, voir `argv`), images chargees, etiquetees et telechargees par
//! l'API Docker (bollard). Chaque outil a un delai ; un processus est tue si
//! sa tache est annulee (`kill_on_drop`).

use std::borrow::Cow;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bollard::Docker;
use bollard::errors::Error as BollardError;
use bollard::query_parameters::{
    CreateContainerOptions, CreateImageOptions, DownloadFromContainerOptions, ImportImageOptions,
    LogsOptions, RemoveContainerOptions, RemoveImageOptions, TagImageOptions,
    UploadToContainerOptions,
};
use bytes::{Bytes, BytesMut};
use futures_util::stream::{self, Stream, StreamExt};
use proto::{EnvValue, ImageRef, LogStream};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};

use shared::ids::ProjectId;

use super::argv::AllowedBin;
use super::cause::{self, OutputTail};
use super::compose_policy;
use super::sandbox::{self, PrepareContainer, PrepareOutput};
use super::{BuildBackend, BuildError, MAX_LOG_LINE, ProgressSink};
use crate::buildkit::{BuildkitLease, ProductionBuildkit};
use crate::docker::{LogStart, assemble_logs, check_managed};

/// Lignes de journal de `railpack prepare` transmises au plus (les
/// dernieres).
const PREPARE_LOG_TAIL: LogStart = LogStart::Tail(2000);
/// Delai de chaque echange avec l'API d'archive (dossier de sortie, lecture
/// d'un fichier de sortie).
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(30);

/// Delai d'un clone ou d'une normalisation Compose.
pub const SHORT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Delai d'un build (buildctl + chargement).
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// Taille maximale de l'archive d'image que `buildctl` envoie a Docker : au
/// dela, `buildctl` est arrete et le build echoue.
pub const MAX_IMAGE_BYTES: u64 = 10 << 30;
/// Sortie standard capturee au plus (sortie de `docker compose config`).
pub const MAX_CAPTURE: usize = 16 << 20;

fn timeout_for(bin: AllowedBin) -> Duration {
    match bin {
        AllowedBin::Git | AllowedBin::DockerCompose => SHORT_TIMEOUT,
        AllowedBin::Buildctl => BUILD_TIMEOUT,
    }
}

fn tool(bin: AllowedBin, message: impl Into<String>) -> BuildError {
    BuildError::Tool {
        tool: bin.label().into(),
        message: message.into(),
    }
}

/// Variables de l'environnement d'un outil dont la valeur n'est jamais
/// secrete (chemins, reglages fixes de `argv` et `clone`). Toutes les autres
/// (jeton Git, variables du projet passees a `docker compose up`...) sont
/// retirees de la cause d'un echec.
const PUBLIC_ENV: &[&str] = &[
    "PATH",
    "LC_ALL",
    "HOME",
    "GIT_TERMINAL_PROMPT",
    "GIT_ALLOW_PROTOCOL",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_GLOBAL",
    "GIT_ASKPASS",
    super::clone::ASKPASS_ENV,
];
/// Longueur minimale (caracteres) d'une valeur retiree de la cause (meme
/// seuil que le masquage du plan de controle) : en dessous, des mots
/// ordinaires seraient effaces sans rien proteger.
const MIN_SECRET_CHARS: usize = 4;
/// Remplacement d'une valeur retiree (comme le jeton Git dans `ProgressSink`).
const SECRET_MASK: &str = "***";

/// Options des outils suivies d'une valeur (a sauter pour trouver la
/// sous-commande).
const VALUE_OPTIONS: &[&str] = &[
    "-p",
    "-f",
    "--env-file",
    "--project-directory",
    "--project-name",
    "--file",
    "--profile",
    "-c",
    "-C",
    "--addr",
];

/// Outil et sous-commande lances, pour le message d'echec :
/// `docker compose config`, `docker compose up web`, `git clone`,
/// `buildctl build`. Sous-commande introuvable : l'outil seul.
fn step_label(bin: AllowedBin, cmd: &Command) -> Cow<'static, str> {
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // `docker compose` : le premier argument est le greffon.
    let skip = usize::from(
        bin == AllowedBin::DockerCompose && args.first().is_some_and(|a| a == "compose"),
    );
    let mut rest = args.iter().enumerate().skip(skip);
    let mut sub = None;
    while let Some((i, a)) = rest.next() {
        if VALUE_OPTIONS.contains(&a.as_str()) {
            rest.next();
        } else if !a.starts_with('-') {
            sub = Some((i, a));
            break;
        }
    }
    let Some((i, sub)) = sub else {
        return bin.label().into();
    };
    let mut label = format!("{} {}", bin.label(), compose_policy::shown(sub));
    // `up ... <service>` : le service est le dernier argument.
    if bin == AllowedBin::DockerCompose
        && sub == "up"
        && let Some(service) = args
            .last()
            .filter(|s| args.len() > i + 1 && !s.starts_with('-'))
    {
        label.push(' ');
        label.push_str(&compose_policy::shown(service));
    }
    label.into()
}

/// Valeurs de l'environnement de `cmd` a ne jamais recopier dans un message
/// (toutes sauf `PUBLIC_ENV`), et chaque ligne d'une valeur de plusieurs
/// lignes ; `MIN_SECRET_CHARS` caracteres au moins.
fn env_secrets(cmd: &Command) -> Vec<EnvValue> {
    let mut out: Vec<EnvValue> = Vec::new();
    let mut add = |v: &str| {
        if v.chars().count() >= MIN_SECRET_CHARS && !out.iter().any(|o| o.expose() == v) {
            out.push(EnvValue::new(v.to_string()));
        }
    };
    for (key, value) in cmd.get_envs() {
        let Some(value) = value else { continue };
        if PUBLIC_ENV.iter().any(|k| key == *k) {
            continue;
        }
        let value = value.to_string_lossy();
        add(&value);
        if value.contains(['\n', '\r']) {
            for line in value.split(['\n', '\r']) {
                add(line.trim());
            }
        }
    }
    // Les plus longues d'abord : une valeur qui en contient une autre est
    // retiree entiere.
    out.sort_by_key(|v| std::cmp::Reverse(v.expose().len()));
    out
}

/// Valeurs retirees de la cause d'un echec de `cmd` : celles de son
/// environnement (`env_secrets`) et celles que le journal masque (jeton Git,
/// valeurs secretes des arguments de build, C6), absentes de
/// l'environnement de `buildctl`. `scrub` masque leur reunion en une passe.
fn failure_secrets(cmd: &Command, sink: &ProgressSink) -> Vec<EnvValue> {
    let mut secrets = env_secrets(cmd);
    secrets.extend(sink.masked_values());
    secrets
}

/// Saute un parametre de CSI jusqu'a son octet final (0x40 a 0x7E).
fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for c in chars.by_ref() {
        if ('\x40'..='\x7e').contains(&c) {
            break;
        }
    }
}

/// Saute une chaine de controle (OSC, DCS, SOS, PM, APC) jusqu'a son
/// terminateur : BEL, ESC \ ou ST (U+009C).
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        match c {
            '\x07' | '\u{9c}' => break,
            '\x1b' if chars.peek() == Some(&'\\') => {
                chars.next();
                break;
            }
            _ => {}
        }
    }
}

/// `text` sans sequences d'echappement de terminal : CSI, chaines de
/// controle (OSC, DCS, SOS, PM, APC), ESC + intermediaires + final, ESC +
/// un caractere, ESC isole, et leurs formes C1 sur un caractere.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']' | 'P' | 'X' | '^' | '_') => skip_string(&mut chars),
                // ESC, intermediaires (0x20 a 0x2F), un octet final.
                Some('\x20'..='\x2f') => {
                    for c in chars.by_ref() {
                        if !('\x20'..='\x2f').contains(&c) {
                            break;
                        }
                    }
                }
                // ESC + un caractere, ou ESC isole en fin de ligne.
                _ => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => skip_string(&mut chars),
            c => out.push(c),
        }
    }
    out
}

/// Ligne qui dit quelque chose (au moins une lettre ou un chiffre une fois
/// les sequences de terminal retirees).
pub(super) fn significant(line: &str) -> bool {
    strip_ansi(line).chars().any(char::is_alphanumeric)
}

/// `text` ou chaque zone couverte par une valeur de `secrets` est remplacee
/// par `SECRET_MASK`, en une passe : les occurrences de toutes les valeurs
/// sont reperees sur le texte d'origine puis reunies (valeurs qui se
/// chevauchent ou dont l'une prefixe l'autre : une seule zone, rien ne
/// reste).
fn scrub(text: &str, secrets: &[EnvValue]) -> String {
    let mut zones: Vec<(usize, usize)> = Vec::new();
    for s in secrets {
        let s = s.expose();
        if s.is_empty() {
            continue;
        }
        let mut from = 0;
        while let Some(i) = text[from..].find(s) {
            let start = from + i;
            zones.push((start, start + s.len()));
            // Occurrences qui se chevauchent : reprise au caractere suivant.
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    if zones.is_empty() {
        return text.to_string();
    }
    zones.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    let mut zones = zones.into_iter().peekable();
    while let Some((start, mut end)) = zones.next() {
        while let Some(&(s, e)) = zones.peek() {
            if s > end {
                break;
            }
            end = end.max(e);
            zones.next();
        }
        out.push_str(&text[pos..start]);
        out.push_str(SECRET_MASK);
        pos = end;
    }
    out.push_str(&text[pos..]);
    out
}

/// Texte d'une ligne de terminal : ce qui suit le dernier `\r` non vide
/// (barre de progression reecrite), caracteres de controle en espace sauf
/// la tabulation (forme `neutralize` du masquage du plan de controle),
/// caracteres invisibles en `?`. `;` et le reste du texte sont gardes tels
/// quels : le plan de controle reconnait ainsi les valeurs secretes qu'il
/// connait.
fn plain_line(text: &str) -> String {
    let text = text
        .rsplit('\r')
        .find(|s| !s.trim().is_empty())
        .unwrap_or("");
    text.chars()
        .map(|c| match c {
            '\t' => '\t',
            c if c.is_control() => ' ',
            c if compose_policy::invisible(c) => '?',
            c => c,
        })
        .collect()
}

/// `text` borne a `MAX_CAUSE_BYTES` octets : coupe sur une frontiere de
/// caractere, puis le mot coupe (peut-etre le debut d'une valeur secrete que
/// le plan de controle ne reconnaitrait plus) est retire entier : recul au
/// dernier blanc, ou au debut de la ligne s'il n'y en a pas (la cause n'est
/// plus que `...`). Seuls les blancs comptent comme limite : une valeur
/// secrete peut contenir `;`, `=`, `:`, `/`, `&`, `,` ou `"`.
fn bound_cause(text: &str) -> String {
    bound_words(text, MAX_CAUSE_BYTES)
}

/// `text` borne a `max` octets (au moins 4), comme `bound_cause`.
fn bound_words(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut cut = max - 3;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let head = &text[..cut];
    // La coupe tombe sur un blanc : aucun mot coupe.
    let head = if text[cut..].starts_with(char::is_whitespace) {
        head
    } else {
        head.rfind(char::is_whitespace).map_or("", |i| &head[..i])
    };
    format!("{}...", head.trim_end())
}

/// Cause d'un echec tiree de la derniere ligne significative de la sortie
/// d'erreur. Valeurs secretes de l'environnement retirees avant tout (et
/// encore apres chaque nettoyage : une valeur entrecoupee de sequences est
/// reconnue aussi), sequences de terminal retirees, ligne nettoyee
/// (`plain_line`), puis bornee large (`bound_cause`) : le plan de controle
/// masque les valeurs qu'il connait puis coupe a sa longueur d'affichage.
fn failure_cause(line: &str, secrets: &[EnvValue]) -> String {
    bound_cause(clean_line(line, secrets).trim())
}

/// Ligne de sortie masquee puis nettoyee (`failure_cause` sans la borne) :
/// valeurs secretes retirees avant tout, et encore apres chaque nettoyage.
fn clean_line(line: &str, secrets: &[EnvValue]) -> String {
    let line = scrub(&strip_ansi(&scrub(line, secrets)), secrets);
    scrub(&plain_line(&line), secrets)
}

/// Cause d'un echec tiree de la fin de la sortie d'erreur (`tail`, lignes
/// significatives, la derniere en dernier). Derniere ligne generique de
/// BuildKit (`cause::is_wrapper`) : les lignes utiles de l'etape en echec,
/// choisies sur les lignes deja masquees et nettoyees, puis la derniere
/// ligne en contexte. Sinon, ou si aucune ligne utile : la derniere ligne
/// seule (`failure_cause`).
fn tool_cause(tail: &[String], secrets: &[EnvValue]) -> Option<String> {
    let last = clean_line(tail.last()?, secrets);
    let last = last.trim();
    if cause::is_wrapper(last) {
        let cleaned: Vec<cause::Line> = tail
            .iter()
            .map(|l| {
                // Masquee d'abord ; le prefixe d'etape `#N` est lu sur la
                // ligne brute, avant le traitement des `\r` (`plain_line`) :
                // un `\r` dans la sortie ne fabrique pas de fausse etape.
                let masked = scrub(l, secrets);
                let (step, rest) = cause::split_step(&masked);
                cause::Line {
                    step: step.map(str::to_string),
                    text: clean_line(rest, secrets),
                }
            })
            .collect();
        let mut shown = String::new();
        for line in cause::useful_lines(&cleaned) {
            let room =
                MAX_USEFUL_BYTES
                    .saturating_sub(shown.len())
                    .saturating_sub(if shown.is_empty() {
                        0
                    } else {
                        USEFUL_SEP.len()
                    });
            if room < MIN_USEFUL_ROOM {
                break;
            }
            let line = bound_words(line.trim(), room.min(MAX_USEFUL_LINE_BYTES));
            if line == "..." {
                continue;
            }
            if !shown.is_empty() {
                shown.push_str(USEFUL_SEP);
            }
            shown.push_str(&line);
        }
        if !shown.is_empty() {
            return Some(format!("{shown} (derniere ligne : {})", context_line(last)));
        }
    }
    Some(bound_cause(last))
}

/// Ligne generique de BuildKit en contexte, bornee a `MAX_CONTEXT_BYTES` ;
/// coupee, son code de sortie (`exit code: 137`, souvent en fin de ligne)
/// passe en tete pour rester visible.
fn context_line(last: &str) -> String {
    if last.len() <= MAX_CONTEXT_BYTES {
        return last.to_string();
    }
    const MARK: &str = "exit code: ";
    let code = last.rfind(MARK).map(|i| {
        let rest = &last[i + MARK.len()..];
        &rest[..rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len())]
    });
    match code {
        Some(code) if (1..=5).contains(&code.len()) => {
            let head = format!("{MARK}{code} - ");
            format!(
                "{head}{}",
                bound_words(last, MAX_CONTEXT_BYTES - head.len())
            )
        }
        _ => bound_words(last, MAX_CONTEXT_BYTES),
    }
}

/// Echec de `step` (code `status`) : la cause est ajoutee si la sortie
/// d'erreur avait une ligne significative (`tool_cause`).
fn failure(
    step: Cow<'static, str>,
    status: impl std::fmt::Display,
    tail: &[String],
    secrets: &[EnvValue],
) -> BuildError {
    let message = match tool_cause(tail, secrets) {
        Some(cause) if !cause.is_empty() => format!("echec ({status}) : {cause}"),
        _ => format!("echec ({status})"),
    };
    BuildError::Tool {
        tool: step,
        message,
    }
}

/// Taille au plus (octets) de la cause d'un echec d'outil envoyee au plan
/// de controle, qui la masque puis la coupe a sa longueur d'affichage.
const MAX_CAUSE_BYTES: usize = 2048;
/// Lignes utiles d'un echec de build (`tool_cause`) : octets au plus pour
/// l'ensemble, pour une ligne, place minimale pour en ajouter une, octets
/// au plus de la derniere ligne en contexte. Avec l'etape et le code, le
/// message tient dans les 512 caracteres affiches par le plan de controle.
const MAX_USEFUL_BYTES: usize = 340;
const MAX_USEFUL_LINE_BYTES: usize = 200;
const MIN_USEFUL_ROOM: usize = 40;
const MAX_CONTEXT_BYTES: usize = 90;
/// Separateur des lignes utiles dans la cause.
const USEFUL_SEP: &str = " | ";

/// Echec de `railpack prepare` (code `code`), avec la derniere ligne
/// significative de ses journaux.
/// Son environnement ne porte aucun secret (`sandbox`) : rien a retirer ici,
/// le plan de controle masque les valeurs du projet.
fn prepare_failure(code: i64, last: Option<&str>) -> BuildError {
    match last.map(|l| failure_cause(l, &[])) {
        Some(cause) if !cause.is_empty() => prepare_err(format!("echec (code {code}) : {cause}")),
        _ => prepare_err(format!("echec (code {code})")),
    }
}

fn image_err(e: BollardError) -> BuildError {
    BuildError::Image(e.to_string())
}

fn prepare_err(message: impl Into<String>) -> BuildError {
    BuildError::Tool {
        tool: "railpack".into(),
        message: message.into(),
    }
}

fn not_found(e: &BollardError) -> bool {
    matches!(
        e,
        BollardError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

/// `depot:etiquette` (l'etiquette suit le dernier `:` apres le dernier `/`).
fn split_tag(image: &ImageRef) -> (&str, &str) {
    match image.0.rsplit_once(':') {
        Some((repo, tag)) if !tag.contains('/') => (repo, tag),
        _ => (image.0.as_str(), "latest"),
    }
}

/// Ajoute `bytes` a la ligne en cours, sans depasser `MAX_LOG_LINE` octets.
fn push_bounded(line: &mut Vec<u8>, bytes: &[u8]) {
    let room = MAX_LOG_LINE.saturating_sub(line.len());
    line.extend_from_slice(&bytes[..bytes.len().min(room)]);
}

/// Envoie chaque ligne de `reader` au journal du build. Lit tout jusqu'a la
/// fin (le processus n'est jamais bloque sur un tube plein) ; une ligne est
/// coupee a `MAX_LOG_LINE` octets, les octets non UTF-8 remplaces. Renvoie
/// la fin bornee de la sortie : ses dernieres lignes significatives
/// (`significant`), telles que lues (masquees au moment de construire la
/// cause, `failure`).
async fn forward_lines<R: AsyncRead + Unpin>(
    reader: R,
    stream: LogStream,
    sink: &ProgressSink,
) -> OutputTail {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut last = OutputTail::default();
    loop {
        let (consumed, complete, eof) = match reader.fill_buf().await {
            Err(_) => break,
            Ok([]) => (0, false, true),
            Ok(buf) => match buf.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    push_bounded(&mut line, &buf[..i]);
                    (i + 1, true, false)
                }
                None => {
                    push_bounded(&mut line, buf);
                    (buf.len(), false, false)
                }
            },
        };
        reader.consume(consumed);
        if complete || (eof && !line.is_empty()) {
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches('\r');
            sink.log(stream, text).await;
            if significant(text) {
                last.push(text.to_string());
            }
            line.clear();
        }
        if eof {
            break;
        }
    }
    last
}

/// Lit `reader` jusqu'au bout (au plus `MAX_CAPTURE` octets).
async fn capture<R: AsyncRead + Unpin>(reader: R) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    reader
        .take(MAX_CAPTURE as u64 + 1)
        .read_to_end(&mut out)
        .await
        .map_err(|e| e.to_string())?;
    if out.len() > MAX_CAPTURE {
        return Err("sortie trop longue".into());
    }
    Ok(out)
}

/// Groupe de processus d'un outil (l'outil en est le chef). Tuer le groupe
/// arrete aussi ses descendants (aides de `git`, processus de `buildctl`),
/// que `kill_on_drop` laisserait vivre.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(unix), allow(dead_code))]
struct ProcessGroup(Option<u32>);

impl ProcessGroup {
    fn of(child: &tokio::process::Child) -> Self {
        Self(child.id())
    }

    /// SIGKILL au groupe ; groupe deja vide : sans effet.
    fn kill(self) {
        #[cfg(unix)]
        if let Some(pid) = self
            .0
            .and_then(|p| i32::try_from(p).ok())
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

/// Tue le groupe de processus a la liberation, sauf si l'outil s'est
/// termine normalement (`finished`) : delai depasse, tache annulee ou echec.
struct GroupGuard {
    group: ProcessGroup,
    armed: bool,
}

impl GroupGuard {
    fn new(child: &tokio::process::Child) -> Self {
        Self {
            group: ProcessGroup::of(child),
            armed: true,
        }
    }

    fn finished(&mut self) {
        self.armed = false;
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if self.armed {
            self.group.kill();
        }
    }
}

/// Archive lue sur `reader`, coupee en erreur au-dela de `cap` octets :
/// `exceeded` est alors positionne et `on_exceed` appele (arret de l'outil
/// qui produit l'archive).
fn capped_archive<R>(
    reader: R,
    cap: u64,
    exceeded: Arc<AtomicBool>,
    on_exceed: impl Fn() + Send + Sync + 'static,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let on_exceed = Arc::new(on_exceed);
    stream::unfold(Some((reader, 0u64)), move |state| {
        let exceeded = exceeded.clone();
        let on_exceed = on_exceed.clone();
        async move {
            let (mut reader, total) = state?;
            let mut buf = BytesMut::with_capacity(64 * 1024);
            match reader.read_buf(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    let total = total.saturating_add(n as u64);
                    if total > cap {
                        exceeded.store(true, Ordering::SeqCst);
                        on_exceed();
                        let e = std::io::Error::other("image trop volumineuse");
                        return Some((Err(e), None));
                    }
                    Some((Ok(buf.freeze()), Some((reader, total))))
                }
                Err(e) => Some((Err(e), None)),
            }
        }
    })
}

/// Processus et API Docker locaux.
#[derive(Clone)]
pub struct LocalBackend {
    docker: Docker,
    buildkit_socket: PathBuf,
    /// buildkitd par projet ; `None` : le socket partage `buildkit_socket`.
    buildkit: Option<Arc<ProductionBuildkit>>,
}

impl std::fmt::Debug for LocalBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalBackend")
            .field("buildkit_socket", &self.buildkit_socket)
            .finish_non_exhaustive()
    }
}

impl LocalBackend {
    /// Socket Docker par defaut ; `buildkit_socket` : socket de buildkitd.
    pub fn connect(buildkit_socket: impl Into<PathBuf>) -> Result<Self, BuildError> {
        Ok(Self {
            docker: Docker::connect_with_socket_defaults().map_err(image_err)?,
            buildkit_socket: buildkit_socket.into(),
            buildkit: None,
        })
    }

    /// Un buildkitd par projet, demarre a la demande.
    #[must_use]
    pub fn with_buildkit(mut self, buildkit: Arc<ProductionBuildkit>) -> Self {
        self.buildkit = Some(buildkit);
        self
    }

    /// Lance l'outil comme chef de son propre groupe de processus.
    fn spawn(
        bin: AllowedBin,
        #[cfg_attr(not(unix), allow(unused_mut))] mut cmd: Command,
    ) -> Result<(tokio::process::Child, GroupGuard), BuildError> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut cmd = tokio::process::Command::from(cmd);
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = cmd
            .spawn()
            .map_err(|e| tool(bin, format!("lancement impossible : {e}")))?;
        let guard = GroupGuard::new(&child);
        Ok((child, guard))
    }

    async fn exec_inner(
        bin: AllowedBin,
        cmd: Command,
        sink: &ProgressSink,
        want_stdout: bool,
    ) -> Result<Vec<u8>, BuildError> {
        let step = step_label(bin, &cmd);
        let secrets = failure_secrets(&cmd, sink);
        let (mut child, mut guard) = Self::spawn(bin, cmd)?;
        let stdout = child.stdout.take().expect("stdout pipe");
        let stderr = child.stderr.take().expect("stderr pipe");
        let out = async {
            if want_stdout {
                capture(stdout).await
            } else {
                forward_lines(stdout, LogStream::Stdout, sink).await;
                Ok(Vec::new())
            }
        };
        let (out, last, status) = tokio::join!(
            out,
            forward_lines(stderr, LogStream::Stderr, sink),
            child.wait()
        );
        let status = status.map_err(|e| tool(bin, e.to_string()))?;
        if !status.success() {
            return Err(failure(step, status, &last.into_lines(), &secrets));
        }
        guard.finished();
        out.map_err(|e| tool(bin, e))
    }

    async fn load(
        &self,
        cmd: Command,
        staging: &ImageRef,
        sink: &ProgressSink,
    ) -> Result<(), BuildError> {
        let bin = AllowedBin::Buildctl;
        let step = step_label(bin, &cmd);
        let secrets = failure_secrets(&cmd, sink);
        let (mut child, mut guard) = Self::spawn(bin, cmd)?;
        let stdout = child.stdout.take().expect("stdout pipe");
        let stderr = child.stderr.take().expect("stderr pipe");
        // Archive `type=docker` de buildctl, envoyee a Docker au fil de l'eau,
        // plafonnee : au dela, buildctl et ses descendants sont tues.
        let exceeded = Arc::new(AtomicBool::new(false));
        let group = guard.group;
        let archive = capped_archive(stdout, MAX_IMAGE_BYTES, exceeded.clone(), move || {
            group.kill()
        });
        let options = ImportImageOptions {
            quiet: true,
            ..Default::default()
        };
        let import = async {
            let mut progress = self.docker.import_image_stream(options, archive, None);
            let mut result = Ok(());
            while let Some(step) = progress.next().await {
                if let Err(e) = step {
                    result = Err(BuildError::Image(format!("chargement dans Docker : {e}")));
                }
            }
            result
        };
        let (imported, last, status) = tokio::join!(
            import,
            forward_lines(stderr, LogStream::Stderr, sink),
            child.wait()
        );
        if exceeded.load(Ordering::SeqCst) {
            return Err(BuildError::Image(format!(
                "image de plus de {} Gio : build arrete",
                MAX_IMAGE_BYTES >> 30
            )));
        }
        let status = status.map_err(|e| tool(bin, e.to_string()))?;
        if !status.success() {
            return Err(failure(step, status, &last.into_lines(), &secrets));
        }
        guard.finished();
        imported?;
        self.docker
            .inspect_image(&staging.0)
            .await
            .map_err(|_| BuildError::Image("image absente apres le chargement".into()))?;
        Ok(())
    }
}

impl LocalBackend {
    /// Pont `ciphera-prepare` : cree s'il manque ; existant, il doit etre a
    /// Ciphera, non interne et sans communication entre conteneurs (sinon
    /// refuse, jamais adopte). Celui d'une version precedente, sans nom
    /// d'interface (filtrage de sortie), est supprime puis recree.
    async fn ensure_prepare_network(&self) -> Result<(), BuildError> {
        let bridge_ok = |n: &bollard::models::NetworkInspect| {
            crate::docker::bridge_name_of(n) == Some(sandbox::PREPARE_NETWORK)
        };
        let check = |n: bollard::models::NetworkInspect| {
            check_managed(sandbox::PREPARE_NETWORK, n.labels.as_ref())
                .map_err(|e| prepare_err(e.to_string()))?;
            let icc_off = n
                .options
                .as_ref()
                .and_then(|o| o.get(sandbox::ICC_OPTION))
                .is_some_and(|v| v == "false");
            if n.internal.unwrap_or(false)
                || n.driver.as_deref() != Some("bridge")
                || !icc_off
                || !bridge_ok(&n)
            {
                return Err(prepare_err(format!(
                    "reseau {} inattendu",
                    sandbox::PREPARE_NETWORK
                )));
            }
            Ok(())
        };
        match self
            .docker
            .inspect_network(sandbox::PREPARE_NETWORK, None)
            .await
        {
            Ok(n) if bridge_ok(&n) => return check(n),
            Ok(n) => {
                // Version precedente : seulement s'il est a Ciphera, sans
                // conteneur rattache (la suppression echoue sinon).
                check_managed(sandbox::PREPARE_NETWORK, n.labels.as_ref())
                    .map_err(|e| prepare_err(e.to_string()))?;
                self.docker
                    .remove_network(sandbox::PREPARE_NETWORK)
                    .await
                    .map_err(|e| prepare_err(e.to_string()))?;
            }
            Err(e) if not_found(&e) => {}
            Err(e) => return Err(prepare_err(e.to_string())),
        }
        match self
            .docker
            .create_network(sandbox::prepare_network_request())
            .await
        {
            Ok(_) => Ok(()),
            // Cree entre-temps : on le reverifie.
            Err(BollardError::DockerResponseServerError {
                status_code: 409, ..
            }) => check(
                self.docker
                    .inspect_network(sandbox::PREPARE_NETWORK, None)
                    .await
                    .map_err(|e| prepare_err(e.to_string()))?,
            ),
            Err(e) => Err(prepare_err(e.to_string())),
        }
    }

    /// Image epinglee du bac a sable, telechargee (par digest) si absente.
    async fn ensure_image(&self, image: &str) -> Result<(), BuildError> {
        match self.docker.inspect_image(image).await {
            Ok(_) => return Ok(()),
            Err(e) if not_found(&e) => {}
            Err(e) => return Err(image_err(e)),
        }
        let options = CreateImageOptions {
            from_image: Some(image.to_string()),
            ..Default::default()
        };
        let mut steps = self.docker.create_image(Some(options), None, None);
        while let Some(step) = steps.next().await {
            step.map_err(|e| BuildError::Image(format!("image du bac a sable : {e}")))?;
        }
        Ok(())
    }

    /// Supprime le conteneur `name` (force : tue d'abord) s'il existe et
    /// est a Ciphera.
    async fn remove_managed_container(&self, name: &str) -> Result<(), BuildError> {
        match self.docker.inspect_container(name, None).await {
            Ok(info) => {
                check_managed(name, info.config.as_ref().and_then(|c| c.labels.as_ref()))
                    .map_err(|e| prepare_err(e.to_string()))?;
            }
            Err(e) if not_found(&e) => return Ok(()),
            Err(e) => return Err(prepare_err(e.to_string())),
        }
        // Avec son volume anonyme de sortie.
        let options = RemoveContainerOptions {
            force: true,
            v: true,
            ..Default::default()
        };
        match self.docker.remove_container(name, Some(options)).await {
            Ok(()) => Ok(()),
            Err(e) if not_found(&e) => Ok(()),
            Err(e) => Err(prepare_err(e.to_string())),
        }
    }

    /// Demarre le conteneur et attend son code de sortie.
    async fn start_and_wait(&self, id: &str) -> Result<i64, BuildError> {
        self.docker
            .start_container(id, None)
            .await
            .map_err(|e| prepare_err(e.to_string()))?;
        let mut wait = self.docker.wait_container(id, None);
        match wait.next().await {
            Some(Ok(resp)) => Ok(resp.status_code),
            Some(Err(BollardError::DockerContainerWaitError { code, .. })) => Ok(code),
            Some(Err(e)) => Err(prepare_err(e.to_string())),
            None => Err(prepare_err("attente du conteneur interrompue")),
        }
    }

    /// Cree `sandbox::OUTPUT_DIR` dans le volume de sortie du conteneur
    /// (cree, pas encore demarre) par l'API d'archive.
    async fn create_output_dir(&self, id: &str) -> Result<(), BuildError> {
        let options = UploadToContainerOptions {
            path: sandbox::PLAN_TARGET.to_string(),
            no_overwrite_dir_non_dir: Some("true".to_string()),
            copy_uidgid: None,
        };
        self.docker
            .upload_to_container(
                id,
                Some(options),
                bollard::body_full(Bytes::from(sandbox::output_dir_archive())),
            )
            .await
            .map_err(|e| prepare_err(format!("dossier de sortie : {e}")))
    }

    /// Fichier `name` de `sandbox::OUTPUT_DIR`, lu par l'API d'archive
    /// (`sandbox::MAX_OUTPUT_ARCHIVE` octets au plus) puis verifie.
    async fn read_output_file(&self, id: &str, name: &str) -> Result<Vec<u8>, BuildError> {
        let options = DownloadFromContainerOptions {
            path: format!("{}/{name}", sandbox::OUTPUT_DIR),
        };
        let mut stream = std::pin::pin!(self.docker.download_from_container(id, Some(options)));
        let mut archive = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| {
                if not_found(&e) {
                    prepare_err(format!("{name} absent de la sortie"))
                } else {
                    prepare_err(format!("lecture de {name} : {e}"))
                }
            })?;
            if archive.len() + chunk.len() > sandbox::MAX_OUTPUT_ARCHIVE {
                return Err(sandbox::output_too_big(name));
            }
            archive.extend_from_slice(&chunk);
        }
        sandbox::read_output_file(&archive, name)
    }

    /// Les deux fichiers de sortie du conteneur termine.
    async fn read_output(&self, id: &str) -> Result<PrepareOutput, BuildError> {
        Ok(PrepareOutput {
            plan: self.read_output_file(id, sandbox::PLAN_FILE).await?,
            info: self.read_output_file(id, sandbox::INFO_FILE).await?,
        })
    }

    /// Journaux du conteneur (dernieres lignes) vers le journal du build.
    /// `exited` : conteneur sorti (son attente a abouti) ; sinon (delai
    /// depasse, attente en echec) il peut ecrire encore et la ligne en
    /// attente est ecartee (`docker::assemble_logs`).
    /// Renvoie la derniere ligne significative (`significant`).
    async fn forward_container_logs(
        &self,
        id: &str,
        exited: bool,
        sink: &ProgressSink,
    ) -> Option<String> {
        let options = LogsOptions {
            stdout: true,
            stderr: true,
            // L'assembleur retire l'horodatage de chaque message partiel.
            timestamps: true,
            tail: PREPARE_LOG_TAIL.docker_tail(),
            ..Default::default()
        };
        // Les messages partiels de Docker (16 Kio) sont rassembles avant
        // l'envoi : le plan de controle masque la ligne entiere.
        let mut lines = assemble_logs(
            self.docker.logs(id, Some(options)),
            PREPARE_LOG_TAIL.window(),
            move || std::future::ready(exited),
        );
        let mut last = None;
        while let Some(line) = lines.next().await {
            sink.log(line.stream, &line.line).await;
            if significant(&line.line) {
                last = Some(line.line);
            }
        }
        last
    }
}

impl BuildBackend for LocalBackend {
    fn buildkit_available(&self) -> bool {
        match &self.buildkit {
            Some(manager) => manager.available(),
            None => self.buildkit_socket.exists(),
        }
    }

    async fn buildkit_for(&self, project: ProjectId) -> Result<BuildkitLease, BuildError> {
        let Some(manager) = &self.buildkit else {
            return Ok(BuildkitLease::shared());
        };
        manager
            .ensure(project)
            .await
            .map_err(|e| tool(AllowedBin::Buildctl, format!("buildkitd du projet : {e}")))
    }

    async fn exec(
        &self,
        bin: AllowedBin,
        cmd: Command,
        sink: &ProgressSink,
        capture: bool,
    ) -> Result<Vec<u8>, BuildError> {
        tokio::time::timeout(timeout_for(bin), Self::exec_inner(bin, cmd, sink, capture))
            .await
            .map_err(|_| tool(bin, "delai depasse"))?
    }

    async fn build_and_load(
        &self,
        cmd: Command,
        staging: &ImageRef,
        sink: &ProgressSink,
    ) -> Result<(), BuildError> {
        let result = tokio::time::timeout(BUILD_TIMEOUT, self.load(cmd, staging, sink))
            .await
            .unwrap_or_else(|_| Err(tool(AllowedBin::Buildctl, "delai depasse")));
        if result.is_err() {
            // Rien ne reste sous le nom provisoire (archive chargee avant
            // l'echec de buildctl, par exemple).
            let _ = self.remove_image(staging).await;
        }
        result
    }

    /// Jamais une image interne ; delai et taille annoncee bornes
    /// (`docker::bounded_pull`).
    async fn pull(&self, image: &ImageRef, sink: &ProgressSink) -> Result<(), BuildError> {
        let failed =
            |e: crate::docker::PullError| BuildError::Image(format!("telechargement : {e}"));
        crate::docker::check_pullable(&image.0).map_err(failed)?;
        let options = CreateImageOptions {
            from_image: Some(image.0.clone()),
            ..Default::default()
        };
        let steps = self.docker.create_image(Some(options), None, None);
        crate::docker::bounded_pull(
            steps,
            crate::docker::PULL_TIMEOUT,
            crate::docker::MAX_PULL_BYTES,
            move |status| async move { sink.log(LogStream::Stdout, &status).await },
        )
        .await
        .map_err(failed)
    }

    async fn tag(&self, source: &ImageRef, target: &ImageRef) -> Result<(), BuildError> {
        let (repo, tag) = split_tag(target);
        let options = TagImageOptions {
            repo: Some(repo.to_string()),
            tag: Some(tag.to_string()),
        };
        self.docker
            .tag_image(&source.0, Some(options))
            .await
            .map_err(image_err)
    }

    async fn prepare(
        &self,
        container: &PrepareContainer,
        sink: &ProgressSink,
    ) -> Result<PrepareOutput, BuildError> {
        self.ensure_prepare_network().await?;
        self.ensure_image(&container.image).await?;
        // Reste d'un build interrompu du meme deploiement.
        self.remove_managed_container(&container.name).await?;
        let options = CreateContainerOptions {
            name: Some(container.name.clone()),
            ..Default::default()
        };
        let created = self
            .docker
            .create_container(Some(options), container.body.clone())
            .await
            .map_err(|e| prepare_err(format!("creation du bac a sable : {e}")))?;
        let outcome = async {
            tokio::time::timeout(ARCHIVE_TIMEOUT, self.create_output_dir(&created.id))
                .await
                .map_err(|_| prepare_err("dossier de sortie : delai depasse"))??;
            tokio::time::timeout(sandbox::PREPARE_TIMEOUT, self.start_and_wait(&created.id))
                .await
                .map_err(|_| prepare_err("delai depasse"))?
        }
        .await;
        // `Ok` : l'attente a abouti, le conteneur est sorti.
        let last = self
            .forward_container_logs(&created.id, outcome.is_ok(), sink)
            .await;
        let output = match outcome {
            Ok(0) => tokio::time::timeout(ARCHIVE_TIMEOUT, self.read_output(&created.id))
                .await
                .unwrap_or_else(|_| Err(prepare_err("lecture de la sortie : delai depasse"))),
            Ok(code) => Err(prepare_failure(code, last.as_deref())),
            Err(e) => Err(e),
        };
        // Supprime dans tous les cas avec son volume (tue d'abord s'il
        // tourne encore).
        let removed = self.remove_managed_container(&created.id).await;
        let output = output?;
        removed?;
        Ok(output)
    }

    async fn remove_image(&self, image: &ImageRef) -> Result<(), BuildError> {
        let options = RemoveImageOptions {
            force: false,
            noprune: false,
            ..Default::default()
        };
        match self
            .docker
            .remove_image(&image.0, Some(options), None)
            .await
        {
            Ok(_) => Ok(()),
            Err(BollardError::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(()),
            Err(e) => Err(image_err(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn output_lines_are_bounded_and_lossy() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let sink = ProgressSink::new(shared::ids::DeploymentId::new(), tx);
        let mut input = b"un\r\ndeux\xff\n".to_vec();
        input.extend(std::iter::repeat_n(b'x', MAX_LOG_LINE + 10));
        input.extend_from_slice(b"\nfin");
        forward_lines(input.as_slice(), LogStream::Stderr, &sink).await;
        drop(sink);
        let mut lines = Vec::new();
        while let Some(proto::AgentToControl::LogLine(l)) = rx.recv().await {
            lines.push(l.line);
        }
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "un");
        assert_eq!(lines[1], "deux\u{fffd}");
        assert_eq!(lines[2].len(), MAX_LOG_LINE);
        assert_eq!(lines[3], "fin");
    }

    #[tokio::test]
    async fn last_significant_line_is_returned() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let sink = ProgressSink::new(shared::ids::DeploymentId::new(), tx);
        let input = b"debut\nerreur : cause\r\n   \n\x1b[2K\n";
        let tail = forward_lines(input.as_slice(), LogStream::Stderr, &sink).await;
        drop(sink);
        assert_eq!(tail.last(), Some("erreur : cause"));
        // Seules les lignes significatives sont gardees dans la fin.
        assert_eq!(
            tail.lines().collect::<Vec<_>>(),
            ["debut", "erreur : cause"]
        );
        // Toutes les lignes vont au journal, meme vides.
        let mut n = 0;
        while rx.recv().await.is_some() {
            n += 1;
        }
        assert_eq!(n, 4);
    }

    use super::super::{argv::ValidatedArg, clone, compose};

    fn arg(s: &str) -> ValidatedArg {
        ValidatedArg::path(s).unwrap()
    }

    #[test]
    fn step_label_names_the_subcommand() {
        let home = arg("/b/home");
        // Projet nomme comme une sous-commande : valeur d'option, sautee.
        let config =
            compose::config_command(&arg("/b/src"), &arg("compose.yml"), &arg("build"), &home);
        assert_eq!(
            step_label(AllowedBin::DockerCompose, &config),
            "docker compose config"
        );
        let up = crate::deploy::compose::up_command(
            &arg("p-1"),
            &arg("/d/compose.json"),
            &ValidatedArg::compose_service("web").unwrap(),
            &home,
            &[],
        );
        assert_eq!(
            step_label(AllowedBin::DockerCompose, &up),
            "docker compose up web"
        );
        let c = clone::Checkout::new(
            "https://github.com/o/r",
            "main",
            "0123456789abcdef0123456789abcdef01234567",
        )
        .unwrap();
        let cl = clone::clone_command(&c, &arg("/b/src"), &home, std::path::Path::new("/a"), None);
        assert_eq!(step_label(AllowedBin::Git, &cl), "git clone");
        let rp = clone::rev_parse_command(&arg("/b/src"), &home);
        assert_eq!(step_label(AllowedBin::Git, &rp), "git rev-parse");
        let bk =
            super::super::buildctl_command(&arg("/run/bk.sock"), Vec::new(), &arg("img"), &home);
        assert_eq!(step_label(AllowedBin::Buildctl, &bk), "buildctl build");
        // Aucune sous-commande : l'outil seul.
        let bare = super::super::argv::command(AllowedBin::DockerCompose, &[]);
        assert_eq!(
            step_label(AllowedBin::DockerCompose, &bare),
            "docker compose"
        );
    }

    #[test]
    fn env_secrets_keep_every_value_but_public_ones() {
        let home = arg("/b/home");
        let env = vec![
            proto::EnvVar {
                key: "DB_PASSWORD".into(),
                value: EnvValue::new("s3cr3t-value".into()),
            },
            proto::EnvVar {
                key: "SHORT".into(),
                value: EnvValue::new("abc".into()),
            },
            proto::EnvVar {
                key: "PEM".into(),
                value: EnvValue::new("ligne-une\nligne-deux".into()),
            },
        ];
        let up = crate::deploy::compose::up_command(
            &arg("p-1"),
            &arg("/d/compose.json"),
            &ValidatedArg::compose_service("web").unwrap(),
            &home,
            &env,
        );
        let got: Vec<String> = env_secrets(&up)
            .iter()
            .map(|v| v.expose().to_string())
            .collect();
        assert!(got.contains(&"s3cr3t-value".to_string()), "{got:?}");
        assert!(got.contains(&"ligne-une".to_string()), "{got:?}");
        assert!(got.contains(&"ligne-deux".to_string()), "{got:?}");
        assert!(!got.iter().any(|v| v == "abc" || v == "/b/home"), "{got:?}");
        // Jeton Git : retire ; reglages fixes : gardes.
        let c = clone::Checkout::new(
            "https://github.com/o/r",
            "main",
            "0123456789abcdef0123456789abcdef01234567",
        )
        .unwrap();
        let token = proto::GitToken::new("ghs_jeton_de_test".into());
        let cl = clone::clone_command(
            &c,
            &arg("/b/src"),
            &home,
            std::path::Path::new("/a"),
            Some(&token),
        );
        let got: Vec<String> = env_secrets(&cl)
            .iter()
            .map(|v| v.expose().to_string())
            .collect();
        assert_eq!(got, ["ghs_jeton_de_test"]);
    }

    #[test]
    fn failure_cause_is_clean_bounded_and_without_secret() {
        let secrets = [EnvValue::new("pa;ss-word-42".into())];
        // ANSI, caracteres de controle (en espace, comme la forme
        // `neutralize` du plan de controle) ; la tabulation reste (le plan
        // de controle la remplace apres son masquage).
        let cause = failure_cause(
            "\x1b[31merror\x1b[0m:\tvariable\x07 \x1b]0;titre\x07absente",
            &secrets,
        );
        assert_eq!(cause, "error:\tvariable  absente");
        // Secret de l'environnement (avec `;`), meme entrecoupe d'ANSI.
        let cause = failure_cause(
            "mot de passe pa;ss-word-42 et pa;\x1b[1mss-wo\x1b[0mrd-42",
            &secrets,
        );
        assert_eq!(cause, "mot de passe *** et ***");
        // Bornee large, coupee sur une frontiere de caractere.
        let cause = failure_cause(&"é".repeat(5000), &secrets);
        assert!(cause.len() <= MAX_CAUSE_BYTES, "{}", cause.len());
        assert!(cause.ends_with("..."));
        // Secret a cheval sur la borne : retire avant la coupe.
        let line = format!("{}pa;ss-word-42{}", "a".repeat(2040), "b".repeat(50));
        let cause = failure_cause(&line, &secrets);
        assert!(!cause.contains("pa;s"), "{cause}");
        assert!(cause.len() <= MAX_CAUSE_BYTES);
    }

    /// I1 : un secret du projet absent de l'environnement de la commande
    /// (etape `config`, `buildctl`, `git`) arrive intact au plan de
    /// controle, qui le reconnait a sa valeur exacte : ni `;` remplace, ni
    /// coupe a 128 octets, ni mot coupe a la borne.
    #[test]
    fn failure_cause_keeps_unknown_values_intact_for_the_control_plane() {
        const SECRET: &str = "Xy;9-k2mq-77fa";
        let cause = failure_cause(&format!("invalid value DB_PASSWORD={SECRET}"), &[]);
        assert_eq!(cause, format!("invalid value DB_PASSWORD={SECRET}"));
        // A cheval sur l'ancienne borne de 128 octets : garde entier.
        let line = format!("{}{SECRET}{}", "a".repeat(120), "b".repeat(50));
        assert!(failure_cause(&line, &[]).contains(SECRET));
        // A cheval sur la nouvelle borne : le mot coupe est retire entier.
        let line = format!("{} {SECRET}{}", "a".repeat(2040), "b".repeat(50));
        let cause = failure_cause(&line, &[]);
        assert!(cause.len() <= MAX_CAUSE_BYTES);
        assert!(!cause.contains("Xy"), "{}", &cause[cause.len() - 20..]);
        assert!(cause.ends_with("..."));
    }

    /// Ligne sans blanc avant la coupe (JSON, URL) : le mot coupe, peut-etre
    /// le debut d'une valeur secrete, est retire entier. Les separateurs
    /// (`;`, `=`, `:`, `/`...) ne comptent pas comme limite : une valeur
    /// secrete peut en contenir.
    #[test]
    fn cause_without_whitespace_before_the_cut_keeps_no_fragment() {
        const SECRET: &str = "Xy;9-k2mq-77fa";
        // 3000 octets sans blanc, secret a cheval sur l'octet 2045.
        let line = format!("{}{SECRET}", "a".repeat(2040));
        let line = format!("{line}{}", "b".repeat(3000 - line.len()));
        assert_eq!(line.len(), 3000);
        assert_eq!(failure_cause(&line, &[]), "...");
        // Ligne JSON : separateurs avant la coupe, secret avec `;` a cheval.
        let head = format!("{{\"k\":\"{}\",\"pw\":\"", "a".repeat(2030));
        let line = format!("{head}{SECRET}\",\"z\":\"{}\"}}", "c".repeat(900));
        assert!(head.len() < 2045 && head.len() + SECRET.len() > 2045);
        let cause = failure_cause(&line, &[]);
        for n in 2..=SECRET.len() {
            assert!(!cause.contains(&SECRET[..n]), "{n} : {cause}");
        }
        assert_eq!(cause, "...");
        // Le message garde l'etape seule, sans morceau.
        let e = failure(
            "docker compose config".into(),
            "exit status: 1",
            &[line],
            &[],
        );
        assert!(!e.to_string().contains("Xy"));
    }

    /// M1 : valeurs qui se chevauchent ou dont l'une prefixe l'autre :
    /// la reunion des occurrences est masquee, rien ne reste.
    #[test]
    fn overlapping_secrets_are_masked_as_one_zone() {
        let secrets = [
            EnvValue::new("abcdefgh".into()),
            EnvValue::new("efghijkl".into()),
        ];
        assert_eq!(scrub("xx abcdefghijkl yy", &secrets), "xx *** yy");
        let secrets = [
            EnvValue::new("abcd".into()),
            EnvValue::new("abcd1234".into()),
        ];
        assert_eq!(scrub("abcd12345 abcd", &secrets), "***5 ***");
        assert_eq!(scrub("rien", &secrets), "rien");
    }

    /// M2 : toutes les sequences d'echappement de terminal, `\r` au milieu
    /// de la ligne, caracteres de controle C0/C1.
    #[test]
    fn terminal_sequences_are_removed_by_family() {
        let c = |s: &str| failure_cause(s, &[]);
        assert_eq!(c("\x1b[1;31mrouge\x1b[0m"), "rouge"); // CSI
        assert_eq!(c("\u{9b}31mrouge"), "rouge"); // CSI C1
        assert_eq!(c("\x1b]0;titre\x07ok"), "ok"); // OSC, BEL
        assert_eq!(c("\x1b]8;;http://x\x1b\\lien"), "lien"); // OSC, ST
        assert_eq!(c("\u{9d}0;titre\u{9c}ok"), "ok"); // OSC C1, ST C1
        assert_eq!(c("\x1bPq#0;2;0\x1b\\ok"), "ok"); // DCS
        assert_eq!(c("\x1bXcache\x1b\\ok"), "ok"); // SOS
        assert_eq!(c("\x1b^prive\x1b\\ok"), "ok"); // PM
        assert_eq!(c("\x1b_cache\x07ok"), "ok"); // APC
        assert_eq!(c("\u{90}dcs\u{9c}ok"), "ok"); // DCS C1
        assert_eq!(c("\x1b(Bok"), "ok"); // ESC + intermediaire + final
        assert_eq!(c("\x1b7ok\x1b8"), "ok"); // ESC + un caractere
        assert_eq!(c("ok\x1b"), "ok"); // ESC isole en fin
        // Barre de progression reecrite : ce qui suit le dernier `\r`.
        assert_eq!(
            c("progression 10%\rprogression 100%\rerror: boom"),
            "error: boom"
        );
        // C0 et C1 restants : en espace.
        assert_eq!(c("a\x01b\x7fc\u{85}d"), "a b c d");
    }

    /// M3 : caracteres invisibles ou bidirectionnels, par famille.
    #[test]
    fn invisible_characters_are_replaced_by_family() {
        for ch in [
            '\u{00AD}',
            '\u{061C}',
            '\u{180E}',
            '\u{200B}',
            '\u{200F}',
            '\u{2028}',
            '\u{2029}',
            '\u{202A}',
            '\u{202E}',
            '\u{2060}',
            '\u{2066}',
            '\u{2069}',
            '\u{FE0F}',
            '\u{FEFF}',
            '\u{E0001}',
            '\u{E0041}',
            '\u{E007F}',
        ] {
            let cause = failure_cause(&format!("a{ch}b"), &[]);
            assert_eq!(cause, "a?b", "U+{:04X}", ch as u32);
        }
    }

    /// M7 : `railpack prepare` en echec : derniere ligne significative de
    /// ses journaux, meme nettoyage.
    #[test]
    fn prepare_failure_carries_the_last_log_line() {
        let e = prepare_failure(
            1,
            Some("\x1b[31mERROR\x1b[0m no start command could be found"),
        );
        assert_eq!(
            e.to_string(),
            "railpack : echec (code 1) : ERROR no start command could be found"
        );
        assert_eq!(
            prepare_failure(2, None).to_string(),
            "railpack : echec (code 2)"
        );
    }

    #[test]
    fn failure_message_names_step_and_cause() {
        let e = failure(
            "docker compose config".into(),
            "exit status: 1",
            &["required variable POSTGRES_PASSWORD is missing a value".into()],
            &[],
        );
        assert_eq!(
            e.to_string(),
            "docker compose config : echec (exit status: 1) : required variable POSTGRES_PASSWORD is missing a value"
        );
        let e = failure("git clone".into(), "exit status: 128", &[], &[]);
        assert_eq!(e.to_string(), "git clone : echec (exit status: 128)");
    }

    /// Fin de sortie construite comme en production (`forward_lines`) :
    /// lignes significatives seules, bornees.
    fn fixture(text: &str) -> Vec<String> {
        let mut tail = OutputTail::default();
        for line in text.lines() {
            if significant(line) {
                tail.push(line.to_string());
            }
        }
        tail.into_lines()
    }

    /// M5 : le prefixe d'etape `#N` est lu sur la ligne brute : un `\r`
    /// dans la sortie (barre de progression, ou texte choisi par le build)
    /// ne fabrique pas une fausse etape en echec.
    #[test]
    fn step_prefix_is_read_before_carriage_returns() {
        let lines = fixture(
            "#5 [2/2] RUN npm ci\n\
             #5 0.4 npm error Missing: zod@3.23.8 from lock file\n\
             #5 0.5 progression 10%\r#7 ERROR: fausse etape\n\
             #5 ERROR: process \"/bin/sh -c npm ci\" did not complete successfully: exit code: 1\n\
             progression 99%\r#9 ERROR: autre fausse etape\n\
             error: failed to solve: process \"/bin/sh -c npm ci\" did not complete successfully: exit code: 1",
        );
        let message = build_failure(&lines, &[]);
        assert!(
            message.contains(": npm error Missing: zod@3.23.8 from lock file (derniere ligne : "),
            "{message}"
        );
        assert!(!message.contains("fausse"), "{message}");
    }

    /// M3 : ligne de contexte trop longue : le code de sortie de l'etape
    /// (137 : memoire, 127 : commande introuvable) reste visible, en tete.
    #[test]
    fn context_keeps_the_exit_code_when_cut() {
        for code in ["137", "127"] {
            let lines = fixture(&format!(
                "#5 [2/2] RUN npm run build\n\
                 #5 3.1 npm error Missing: zod@3.23.8 from lock file\n\
                 #5 ERROR: process \"/bin/sh -c npm ci && npm run build --workspaces --if-present\" did not complete successfully: exit code: {code}\n\
                 error: failed to solve: process \"/bin/sh -c npm ci && npm run build --workspaces --if-present\" did not complete successfully: exit code: {code}"
            ));
            let message = build_failure(&lines, &[]);
            assert!(
                message.contains(&format!(
                    "(derniere ligne : exit code: {code} - error: failed to solve: process"
                )),
                "{message}"
            );
            assert!(message.ends_with("...)"), "{message}");
        }
        // Ligne courte : inchangee, rien d'ajoute.
        let lines = fixture(
            "#5 0.1 E: Unable to locate package foo\n\
             #5 ERROR: process \"/bin/sh -c x\" did not complete successfully: exit code: 100\n\
             error: process \"/bin/sh -c x\" exit code: 100",
        );
        assert!(
            build_failure(&lines, &[])
                .ends_with("(derniere ligne : error: process \"/bin/sh -c x\" exit code: 100)")
        );
    }

    fn build_failure(lines: &[String], secrets: &[EnvValue]) -> String {
        failure("buildctl build".into(), "exit status: 1", lines, secrets).to_string()
    }

    /// Longueur affichee au plus par le plan de controle
    /// (`deployments::MAX_MESSAGE_CHARS`) : tout le message y tient.
    const CONTROL_PLANE_MAX_CHARS: usize = 512;

    /// C8 : derniere ligne generique de BuildKit : les lignes utiles de
    /// l'etape en echec, puis la derniere ligne en contexte.
    #[test]
    fn build_failure_shows_the_real_cause() {
        let npm = build_failure(
            &fixture(include_str!(
                "../../tests/fixtures/build-failures/npm-ci-lock.log"
            )),
            &[],
        );
        assert!(
            npm.starts_with(
                "buildctl build : echec (exit status: 1) : npm error `npm ci` can only install packages when your package.json and package-lock.json or npm-shrinkwrap.json are in sync."
            ),
            "{npm}"
        );
        assert!(
            npm.contains(" | npm error Missing: zod@3.23.8 from lock file | npm error Invalid: lock file's express@4.18.2 does not satisfy express@4.21.1 (derniere ligne : exit code: 1 - error: failed to solve: process \"/bin/sh -c npm ci\""),
            "{npm}"
        );
        assert!(npm.ends_with(")"), "{npm}");
        assert!(!npm.contains("A complete log"), "{npm}");
        for (file, want) in [
            (
                include_str!("../../tests/fixtures/build-failures/pip-install.log"),
                "ERROR: Could not find a version that satisfies the requirement djangoo==5.1 (from versions: none) | ERROR: No matching distribution found for djangoo==5.1 (derniere ligne : ",
            ),
            (
                include_str!("../../tests/fixtures/build-failures/cargo-build.log"),
                "error[E0425]: cannot find value `config` in this scope | error: could not compile `app` (bin \"app\") due to 1 previous error (derniere ligne : ",
            ),
            (
                include_str!("../../tests/fixtures/build-failures/copy-missing.log"),
                "\"/config/settings.json\": not found (derniere ligne : ",
            ),
            (
                include_str!("../../tests/fixtures/build-failures/apt-install.log"),
                "echec (exit status: 1) : E: Unable to locate package postgresql-clientt (derniere ligne : ",
            ),
        ] {
            let message = build_failure(&fixture(file), &[]);
            assert!(message.contains(want), "{message}");
            assert!(
                message.chars().count() <= CONTROL_PLANE_MAX_CHARS,
                "{message}"
            );
        }
    }

    /// Rien d'utile : le message est exactement celui d'avant (derniere
    /// ligne seule).
    #[test]
    fn build_failure_without_useful_line_is_unchanged() {
        let lines = fixture(include_str!(
            "../../tests/fixtures/build-failures/no-useful-line.log"
        ));
        let last = lines.last().cloned().unwrap();
        assert_eq!(build_failure(&lines, &[]), build_failure(&[last], &[]));
        assert_eq!(
            build_failure(&lines, &[]),
            "buildctl build : echec (exit status: 1) : error: failed to solve: process \"/bin/sh -c /build.sh\" did not complete successfully: exit code: 3"
        );
        // Derniere ligne non generique : seule elle compte, meme si des
        // lignes d'erreur la precedent.
        let lines = fixture("error: premier\nrequired variable X is missing a value");
        assert_eq!(
            build_failure(&lines, &[]),
            "buildctl build : echec (exit status: 1) : required variable X is missing a value"
        );
    }

    /// Lignes utiles longues : chacune coupee sur un mot entier (jamais un
    /// morceau de valeur que le plan de controle ne reconnaitrait plus), le
    /// tout tient dans la longueur affichee par le plan de controle.
    #[test]
    fn useful_lines_are_cut_on_whole_words() {
        const UNKNOWN: &str = "Xy;9-k2mq-77fa";
        let mut lines = vec!["#5 [2/2] RUN make".to_string()];
        for i in 0..3 {
            lines.push(format!(
                "#5 1.0 error: {i} {} {UNKNOWN}{}",
                "mot ".repeat(48),
                "z".repeat(300)
            ));
        }
        lines.push(
            "#5 ERROR: process \"/bin/sh -c make\" did not complete successfully: exit code: 2"
                .into(),
        );
        lines.push(format!(
            "error: failed to solve: process \"/bin/sh -c make {}\" did not complete successfully: exit code: 2",
            "arg ".repeat(100)
        ));
        let message = build_failure(&lines, &[]);
        assert!(
            message.chars().count() <= CONTROL_PLANE_MAX_CHARS,
            "{message}"
        );
        assert!(message.contains("error: 0 mot"), "{message}");
        for n in 2..=UNKNOWN.len() {
            assert!(!message.contains(&UNKNOWN[..n]), "{n} : {message}");
        }
        assert!(message.ends_with("...)"), "{message}");
    }

    /// Le masquage (valeurs des arguments de build secrets, C6, et de
    /// l'environnement) se fait AVANT le choix des lignes : aucun secret ni
    /// morceau de secret dans la cause.
    #[test]
    fn build_failure_cause_never_carries_a_secret() {
        const SECRET: &str = "npm_tok-9f8e7d6c5b4a";
        let raw = include_str!("../../tests/fixtures/build-failures/secret-in-output.log")
            .replace("@@SECRET@@", SECRET);
        let args = proto::BuildArgs {
            vars: vec![proto::BuildVar {
                key: "NPM_TOKEN".into(),
                value: Some(EnvValue::new(SECRET.into())),
                secret: true,
            }],
            confirmed: Vec::new(),
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let sink =
            ProgressSink::new(shared::ids::DeploymentId::new(), tx).redacting(None, Some(&args));
        let message = build_failure(&fixture(&raw), &sink.masked_values());
        assert!(
            message.contains("authentication token *** was rejected"),
            "{message}"
        );
        for n in 4..=SECRET.len() {
            for w in SECRET.as_bytes().windows(n) {
                let w = std::str::from_utf8(w).unwrap();
                assert!(!message.contains(w), "{w} : {message}");
            }
        }
        // Secret entrecoupe de sequences de terminal : reconnu aussi.
        let raw = raw.replace(SECRET, "npm_tok-9f8e\x1b[1m7d6c5b4a\x1b[0m");
        let message = build_failure(&fixture(&raw), &sink.masked_values());
        assert!(!message.contains("7d6c5b4a"), "{message}");
        // Jeton Git aussi.
        let token = proto::GitToken::new("ghs_jeton_de_test".into());
        let sink = sink.redacting(Some(&token), None);
        assert!(
            sink.masked_values()
                .iter()
                .any(|v| v.expose() == "ghs_jeton_de_test")
        );
    }

    /// Faux outil : ce binaire de test relance sur ce seul test, avec
    /// `FAKE_TOOL` ; ecrit sur sa sortie d'erreur puis sort en 1. Sans
    /// `FAKE_TOOL` (execution normale des tests) : ne fait rien.
    const FAKE_TOOL: &str = "CIPHERA_TEST_FAKE_TOOL";
    const FAKE_SECRET_ENV: &str = "CIPHERA_ENV_POSTGRES_PASSWORD";
    const FAKE_HEX_ENV: &str = "CIPHERA_TEST_FAKE_HEX";

    /// C8 de bout en bout : sortie d'erreur reelle d'un outil, valeur secrete
    /// d'un argument de build (connue du seul masquage du journal) : la
    /// cause montre la ligne utile, masquee.
    #[tokio::test]
    async fn failed_build_message_shows_the_masked_real_cause() {
        const SECRET: &str = "npm_tok-9f8e7d6c5b4a";
        let hex: String = SECRET.bytes().map(|b| format!("{b:02x}")).collect();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "build::local::tests::fake_tool_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(FAKE_TOOL, "1")
        .env(FAKE_HEX_ENV, &hex)
        .stdin(Stdio::null());
        let args = proto::BuildArgs {
            vars: vec![proto::BuildVar {
                key: "NPM_TOKEN".into(),
                value: Some(EnvValue::new(SECRET.into())),
                secret: true,
            }],
            confirmed: Vec::new(),
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let sink =
            ProgressSink::new(shared::ids::DeploymentId::new(), tx).redacting(None, Some(&args));
        let result = LocalBackend::exec_inner(AllowedBin::Buildctl, cmd, &sink, false).await;
        drop(sink);
        let Err(BuildError::Tool { message, .. }) = result else {
            panic!("echec attendu : {result:?}");
        };
        assert!(
            message.contains(") : npm error 401 Unauthorized - GET https://npm.pkg.example/@acme%2fui - authentication token *** was rejected (derniere ligne : "),
            "{message}"
        );
        assert!(!message.contains("9f8e7d6c"), "{message}");
        // Le journal reste masque ligne a ligne, comme avant.
        while let Some(m) = rx.recv().await {
            if let proto::AgentToControl::LogLine(l) = m {
                assert!(!l.line.contains(SECRET), "{}", l.line);
            }
        }
    }

    #[test]
    fn fake_tool_child() {
        use std::io::Write;
        if std::env::var_os(FAKE_TOOL).is_none() {
            return;
        }
        let mut err = std::io::stderr();
        // Sortie de buildctl avec une valeur que l'environnement ne donne
        // qu'en hexadecimal (seul le masquage du journal la connait).
        if let Ok(hex) = std::env::var(FAKE_HEX_ENV) {
            let secret: String = (0..hex.len())
                .step_by(2)
                .map(|i| char::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap()))
                .collect();
            let out = include_str!("../../tests/fixtures/build-failures/secret-in-output.log")
                .replace("@@SECRET@@", &secret);
            let _ = err.write_all(out.as_bytes());
            let _ = err.flush();
            std::process::exit(1);
        }
        let secret = std::env::var(FAKE_SECRET_ENV).unwrap_or_default();
        let _ = write!(
            err,
            "\x1b[1m[+] Running 0/1\x1b[0m\n\
             required variable POSTGRES_PASSWORD is missing a value: \x1b[31m{secret}\x1b[0m\n\
             \x20\x20\x20\n\
             \x1b[2K\n"
        );
        let _ = err.flush();
        std::process::exit(1);
    }

    #[tokio::test]
    async fn failed_tool_message_carries_the_last_stderr_line() {
        const SECRET: &str = "mot-de-passe-du-projet";
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "build::local::tests::fake_tool_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(FAKE_TOOL, "1")
        .env(FAKE_SECRET_ENV, SECRET)
        .stdin(Stdio::null());
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let sink = ProgressSink::new(shared::ids::DeploymentId::new(), tx);
        let result = LocalBackend::exec_inner(AllowedBin::DockerCompose, cmd, &sink, false).await;
        drop(sink);
        let Err(BuildError::Tool { tool, message }) = result else {
            panic!("echec attendu : {result:?}");
        };
        assert!(tool.starts_with("docker compose"), "{tool}");
        assert!(message.starts_with("echec ("), "{message}");
        assert!(
            message.ends_with(") : required variable POSTGRES_PASSWORD is missing a value: ***"),
            "{message}"
        );
        assert!(
            !message.contains(SECRET) && !message.contains('\x1b'),
            "{message}"
        );
        // La sortie d'erreur va toujours au journal, ligne a ligne.
        let mut stderr = Vec::new();
        while let Some(m) = rx.recv().await {
            if let proto::AgentToControl::LogLine(l) = m
                && l.stream == LogStream::Stderr
            {
                stderr.push(l.line);
            }
        }
        assert!(
            stderr.iter().any(|l| l.contains("POSTGRES_PASSWORD")),
            "{stderr:?}"
        );
    }

    #[tokio::test]
    async fn archive_is_cut_above_the_cap() {
        let data = vec![7u8; 100_000];
        let exceeded = Arc::new(AtomicBool::new(false));
        let called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = called.clone();
        let archive = capped_archive(
            std::io::Cursor::new(data.clone()),
            64 * 1024,
            exceeded.clone(),
            move || {
                c.fetch_add(1, Ordering::SeqCst);
            },
        );
        let items: Vec<_> = archive.collect().await;
        assert!(items.last().is_some_and(Result::is_err));
        assert!(exceeded.load(Ordering::SeqCst));
        assert_eq!(called.load(Ordering::SeqCst), 1);

        // Au plafond exactement : tout passe.
        let exceeded = Arc::new(AtomicBool::new(false));
        let archive = capped_archive(
            std::io::Cursor::new(data.clone()),
            data.len() as u64,
            exceeded.clone(),
            || panic!("sous le plafond"),
        );
        let items: Vec<_> = archive.collect().await;
        let total: usize = items.iter().map(|i| i.as_ref().unwrap().len()).sum();
        assert_eq!(total, data.len());
        assert!(!exceeded.load(Ordering::SeqCst));
    }

    #[test]
    fn tags_split_after_the_last_slash() {
        let r = |s: &str| ImageRef(s.to_string());
        assert_eq!(
            split_tag(&r("ciphera.invalid/web-prod:abc")),
            ("ciphera.invalid/web-prod", "abc")
        );
        assert_eq!(
            split_tag(&r("ciphera.invalid/staging/abc-web:build")),
            ("ciphera.invalid/staging/abc-web", "build")
        );
        assert_eq!(
            split_tag(&r("localhost:5000/app")),
            ("localhost:5000/app", "latest")
        );
        assert_eq!(split_tag(&r("nginx")), ("nginx", "latest"));
    }
}
