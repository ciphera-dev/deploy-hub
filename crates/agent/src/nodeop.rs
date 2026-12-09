//! Assistant root du noeud : `ciphera-agent node-op`, lance en root par
//! l'unite oneshot `ciphera-nodeop.service`, elle-meme declenchee par
//! `ciphera-nodeop.path` quand l'agent depose une demande. Sur le modele du
//! signataire `ciphera-certsign` : fichier de demande, unite `.path`,
//! oneshot, dossier de rejet.
//!
//! Partage des dossiers (aucun n'est jamais choisi par l'agent) :
//! - [`REQUESTS_DIR`] (compte de l'agent) : l'agent y ecrit
//!   `<op_id>.json` ([`OpRequest`], renommage atomique, 0640) et, une fois un
//!   resultat lu, l'accuse `<op_id>.ack` ;
//! - [`RESULTS_DIR`] (root, 0750, groupe de l'agent) : root y ecrit
//!   `<op_id>.json`, que l'agent lit sans pouvoir l'ecrire ni le retirer ;
//! - [`REJECTS_DIR`] (root, 0700) : demandes refusees avant lecture
//!   (lien, proprietaire, droits, taille, JSON, champ inconnu) ;
//! - [`SECRETS_DIR`] (root, 0750, groupe de l'agent, sur `/run`, tmpfs) :
//!   seul passage du mot de passe root, voir [`ServerOp::ResetRootPassword`]
//!   plus bas.
//!
//! Chaque dossier est ouvert une fois sans suivre de lien
//! (`O_DIRECTORY|O_NOFOLLOW`), son proprietaire verifie sur le descripteur,
//! puis tous les acces passent par `/proc/self/fd/<n>/<nom>` : un dossier
//! remplace par l'agent (proprietaire de `/var/lib/ciphera-agent`) apres
//! cette ouverture ne detourne aucune ecriture de root. Les noms de fichiers
//! ecrits par root viennent seulement d'un [`Uuid`] relu et remis en forme
//! canonique, ou sont choisis par root (rejets).
//!
//! Un passage traite une demande au plus ; `cli_main` le fait durer au moins
//! [`MIN_PASS_INTERVAL`] : une demande toutes les 5 s au plus. Commandes a
//! arguments fixes, chemins absolus, sans shell, environnement vide, delai de
//! [`COMMAND_TIMEOUT`] puis arret du groupe de processus et, pour une unite
//! transitoire (`ciphera-nodeop-<op_id>-<etape>.service`), `systemctl stop`
//! de cette unite ; `ExecStopPost` de `ciphera-nodeop.service` arrete aussi
//! celles qu'un arret de l'assistant laisserait.
//!
//! Le role vient du marqueur root `/etc/ciphera-updater/role` (`node`, pose
//! par `install.sh --join`), jamais d'`agent.env`, que le compte de l'agent
//! peut ecrire : sans ce marqueur, chaque demande est refusee.
//!
//! Ordres signes (decision « Actions root des noeuds », I2) : une demande
//! porte l'enveloppe [`SignedOp`] du plan de controle, passee telle quelle
//! par l'agent. Avant toute execution, l'assistant verifie, dans
//! [`TRUST_DIR`] (root 0755, ecrit par `ciphera-agent join`, jamais par le
//! compte de l'agent) : la cle publique [`OPS_PUB_FILE`], le serveur vise
//! ([`SERVER_ID_FILE`], identifiant du certificat rendu a l'enrolement),
//! l'echeance, puis l'`op_id` dans le journal des ordres deja recus
//! ([`JOURNAL_DIR`], root 0700) : un ordre n'est execute qu'une fois. Tout
//! echec donne `Failed`, sans rien lancer.
//!
//! Politique du serveur (I3) : [`POLICY_FILE`] dans [`TRUST_DIR`] liste les
//! actions permises (une par ligne, [`POLICY_ACTIONS`]) ; absent : toutes.
//! Lu sans suivre de lien, a root et non modifiable par d'autres, strict :
//! illisible ou malforme, il refuse tout.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use proto::{MAX_OUTCOME_TEXT, MAX_SSH_KEY_LEN, ServerOp, ServerOpOutcome};
use rand::TryRng;
use rand::rngs::SysRng;
use serde::{Deserialize, Serialize};
use shared::opsig::{MAX_CLOCK_SKEW, PublicKey, SignedOp};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Demandes deposees par l'agent (agent : ecriture ; root : lecture).
pub const REQUESTS_DIR: &str = "/var/lib/ciphera-agent/node-ops";
/// Resultats ecrits par root (root : ecriture ; agent : lecture).
pub const RESULTS_DIR: &str = "/var/lib/ciphera-agent/node-op-results";
/// Demandes refusees avant lecture (root seulement).
pub const REJECTS_DIR: &str = "/var/lib/ciphera-agent/node-op-rejects";
/// Mot de passe root en transit vers l'agent (tmpfs, root, groupe de
/// l'agent).
pub const SECRETS_DIR: &str = "/run/ciphera-agent/node-op-secrets";
/// Marqueur root du role de la machine (`install.sh --join`).
pub const ROLE_FILE: &str = "/etc/ciphera-updater/role";
/// Compte de l'agent, seul proprietaire admis des demandes.
pub const AGENT_ACCOUNT: &str = "ciphera-agent";
/// Dossier d'etat de l'updater (root 0700).
pub const UPDATER_STATE_DIR: &str = "/var/lib/ciphera-updater";
/// Demande de mise a jour du noeud, ecrite par root dans
/// [`UPDATER_STATE_DIR`] et lue par `ciphera-updater.service` (meme nom que
/// `updater::NODE_REQUEST_FILE` du cli).
pub const NODE_UPDATE_REQUEST: &str = "node-request";
/// Rejets traites par passage au plus (le reste au passage suivant).
pub const MAX_REJECTS_PER_PASS: usize = 8;
/// Confiance du noeud (root 0755) : cle publique des ordres, serveur vise,
/// politique. Ecrit par `ciphera-agent join` et `install.sh` (root).
pub const TRUST_DIR: &str = "/etc/ciphera-nodeop";
/// Cle publique de verification des ordres (`ed25519 <base64>`, root 0644).
pub const OPS_PUB_FILE: &str = "ops.pub";
/// Identifiant du serveur (`<uuid>`, root 0644), celui du certificat rendu a
/// l'enrolement.
pub const SERVER_ID_FILE: &str = "server-id";
/// Actions permises sur ce serveur (root 0644, facultatif).
pub const POLICY_FILE: &str = "policy";
/// Noms des actions dans [`POLICY_FILE`].
pub const POLICY_ACTIONS: [&str; 5] = [
    "reboot",
    "system_update",
    "agent_update",
    "set_ssh_keys",
    "reset_root_password",
];
/// Journal des ordres deja recus (root 0700, `StateDirectory=` de
/// `ciphera-nodeop.service`).
pub const JOURNAL_DIR: &str = "/var/lib/ciphera-nodeop";
const JOURNAL_FILE: &str = "seen";
const MAX_TRUST_FILE_BYTES: u64 = 4096;
const MAX_JOURNAL_BYTES: u64 = 256 * 1024;

/// Taille maximale d'une demande (64 cles de 1024 octets, echappements
/// JSON compris).
pub const MAX_REQUEST_BYTES: u64 = 256 * 1024;
const MAX_RESULT_BYTES: u64 = 16 * 1024;
const MAX_AUTHORIZED_KEYS_BYTES: u64 = 1024 * 1024;
const MAX_OS_RELEASE_BYTES: u64 = 64 * 1024;
/// Duree minimale d'un passage qui a traite une demande.
pub const MIN_PASS_INTERVAL: Duration = Duration::from_secs(5);
/// Delai d'une commande (mise a jour du systeme, de l'agent).
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Delai de `chpasswd` et de `systemctl reboot`.
const SHORT_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// Attente de l'accuse de l'agent (mot de passe root, redemarrage).
pub const ACK_WAIT: Duration = Duration::from_secs(60);
/// Attente de l'accuse avant un redemarrage.
const REBOOT_ACK_WAIT: Duration = Duration::from_secs(30);
/// Un resultat jamais accuse est retire apres ce delai.
pub const RESULT_TTL: Duration = Duration::from_secs(3600);
/// Intervalle de lecture des resultats par l'agent.
pub const RESULT_POLL: Duration = Duration::from_secs(1);
/// Rejets gardes pour examen.
const MAX_REJECTS: usize = 50;
/// Un rejet est retire apres ce delai.
const REJECT_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// Longueur du mot de passe root.
pub const PASSWORD_LEN: usize = 24;
/// 64 symboles : un octet de `SysRng` masque sur 6 bits, sans biais.
const PASSWORD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

const BEGIN: &str = "# BEGIN CIPHERA";
const END: &str = "# END CIPHERA";
const AUTHORIZED_KEYS: &str = "authorized_keys";
const KEY_TYPES: [&str; 5] = [
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];
const MIN_RSA_BITS: usize = 3072;

const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
const SYSTEMCTL: &str = "/usr/bin/systemctl";
const APT_GET: &str = "/usr/bin/apt-get";
const DNF: &str = "/usr/bin/dnf";
const CHPASSWD: &str = "/usr/sbin/chpasswd";
/// Updater de Ciphera (role noeud), avec son bac a sable.
const UPDATER_SERVICE: &str = "ciphera-updater.service";
/// PATH des commandes lancees (environnement vide sinon).
#[cfg(unix)]
const CHILD_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

/// Refus sans le marqueur root `node`.
const NOT_A_NODE: &str = "Action réservée à un serveur distant (marqueur root \
                          /etc/ciphera-updater/role absent ou invalide) : refusée.";
/// Mot de passe change mais jamais remis a l'agent.
const PASSWORD_LOST: &str = "Mot de passe root changé mais non transmis à temps \
                             (effacé) : relancer l'action.";
/// Noeud enrole avant les ordres signes : aucune cle de verification.
const NO_OPS_KEY: &str = "Nœud enrôlé sans clé de signature des ordres \
                          (/etc/ciphera-nodeop/ops.pub absent) : toute action est refusée ; \
                          réenrôler ce serveur (ciphera-agent join) avec ce panneau.";

/// Demande deposee par l'agent : `<op_id>.json` dans [`REQUESTS_DIR`].
/// L'ordre signe est passe tel quel ; `op_id` doit etre celui de l'ordre.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpRequest {
    pub op_id: Uuid,
    pub signed: SignedOp,
}

/// Resultat ecrit par root. Le mot de passe root n'y figure jamais :
/// [`Stored::RootPasswordInRun`] annonce seulement son passage par
/// [`SECRETS_DIR`].
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredResult {
    op_id: Uuid,
    outcome: Stored,
}

#[derive(Serialize, Deserialize)]
enum Stored {
    Done,
    Refused(String),
    Failed(String),
    RootPasswordInRun,
}

/// Chemins et comptes de l'assistant.
#[derive(Clone, Debug)]
pub struct NodePaths {
    pub requests: PathBuf,
    pub results: PathBuf,
    pub rejects: PathBuf,
    pub secrets: PathBuf,
    /// `/root/.ssh`.
    pub ssh_dir: PathBuf,
    /// `/etc/os-release`, et `/usr/lib/os-release` (repli, et cible du lien
    /// standard des distributions).
    pub os_release: PathBuf,
    pub usr_os_release: PathBuf,
    /// Dossier d'etat de l'updater (`/var/lib/ciphera-updater`, root 0700) :
    /// demande de mise a jour du noeud ([`NODE_UPDATE_REQUEST`]).
    pub updater_state: PathBuf,
    pub role: PathBuf,
    /// [`TRUST_DIR`] : cle des ordres, serveur, politique.
    pub trust: PathBuf,
    /// [`JOURNAL_DIR`] : ordres deja recus.
    pub journal: PathBuf,
    /// Proprietaire exige des demandes et de leur dossier ; groupe des
    /// resultats et du mot de passe en transit.
    pub agent_uid: u32,
    pub agent_gid: u32,
    /// Proprietaire exige des fichiers de root (0 ; l'utilisateur courant
    /// sous [`NodePaths::under`]).
    pub root_uid: u32,
}

impl NodePaths {
    /// Chemins de production ; comptes lus dans `/etc/passwd`
    /// (`u32::MAX` si le compte de l'agent manque : tout est alors refuse).
    pub fn system() -> NodePaths {
        let (agent_uid, agent_gid) =
            shared::owner::account_ids(AGENT_ACCOUNT).unwrap_or((u32::MAX, u32::MAX));
        NodePaths {
            requests: REQUESTS_DIR.into(),
            results: RESULTS_DIR.into(),
            rejects: REJECTS_DIR.into(),
            secrets: SECRETS_DIR.into(),
            ssh_dir: "/root/.ssh".into(),
            os_release: "/etc/os-release".into(),
            usr_os_release: "/usr/lib/os-release".into(),
            updater_state: UPDATER_STATE_DIR.into(),
            role: ROLE_FILE.into(),
            trust: TRUST_DIR.into(),
            journal: JOURNAL_DIR.into(),
            agent_uid,
            agent_gid,
            root_uid: 0,
        }
    }

    /// Meme arborescence sous `root`, comptes = utilisateur courant (tests,
    /// sans root ; jamais appele par le binaire).
    #[doc(hidden)]
    pub fn under(root: &Path) -> NodePaths {
        let (uid, gid) = current_ids();
        let at = |p: &str| root.join(p.trim_start_matches('/'));
        NodePaths {
            requests: at(REQUESTS_DIR),
            results: at(RESULTS_DIR),
            rejects: at(REJECTS_DIR),
            secrets: at(SECRETS_DIR),
            ssh_dir: at("/root/.ssh"),
            os_release: at("/etc/os-release"),
            usr_os_release: at("/usr/lib/os-release"),
            updater_state: at(UPDATER_STATE_DIR),
            role: at(ROLE_FILE),
            trust: at(TRUST_DIR),
            journal: at(JOURNAL_DIR),
            agent_uid: uid,
            agent_gid: gid,
            root_uid: uid,
        }
    }
}

fn current_ids() -> (u32, u32) {
    #[cfg(unix)]
    {
        (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw(),
        )
    }
    #[cfg(not(unix))]
    {
        (0, 0)
    }
}

// --- cote agent --------------------------------------------------------------

/// Depose un ordre signe pour l'assistant root ([`REQUESTS_DIR`]), tel
/// quel : seul l'assistant le verifie.
pub fn submit(signed: &SignedOp) -> io::Result<()> {
    submit_in(&NodePaths::system(), signed)
}

/// [`submit`] dans `paths` : `<op_id>.json` en 0640, ecrit a cote puis
/// renomme (jamais lu a moitie ecrit).
pub fn submit_in(paths: &NodePaths, signed: &SignedOp) -> io::Result<()> {
    if !signed.within_bounds() {
        return Err(io::Error::other("ordre trop long"));
    }
    let op_id = signed.op_id;
    let json = serde_json::to_vec(&OpRequest {
        op_id,
        signed: signed.clone(),
    })
    .map_err(io::Error::other)?;
    if json.len() as u64 > MAX_REQUEST_BYTES {
        return Err(io::Error::other("demande trop longue"));
    }
    fs::create_dir_all(&paths.requests)?;
    let tmp = paths.requests.join(format!(".{op_id}.json.tmp"));
    let _ = fs::remove_file(&tmp);
    let mut file = create_new(&tmp, 0o640)?;
    file.write_all(&json)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, paths.requests.join(request_name(op_id)))
}

/// Resultat de `op_id` s'il est pret, puis accuse depose (il n'est plus
/// rendu ensuite, root le retire). Le mot de passe root est lu sur `/run`.
pub fn take_result(op_id: Uuid) -> io::Result<Option<ServerOpOutcome>> {
    take_result_in(&NodePaths::system(), op_id)
}

/// [`take_result`] dans `paths`.
pub fn take_result_in(paths: &NodePaths, op_id: Uuid) -> io::Result<Option<ServerOpOutcome>> {
    if fs::symlink_metadata(paths.requests.join(ack_name(op_id))).is_ok() {
        return Ok(None);
    }
    let bytes = match open_read(&paths.results.join(request_name(op_id)))
        .and_then(|f| read_capped(f, MAX_RESULT_BYTES))
    {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let stored: StoredResult =
        serde_json::from_slice(&bytes).map_err(|_| io::Error::other("resultat illisible"))?;
    if stored.op_id != op_id {
        return Err(io::Error::other("resultat d'une autre action"));
    }
    let outcome = match stored.outcome {
        Stored::Done => ServerOpOutcome::Done,
        Stored::Refused(m) => ServerOpOutcome::Refused(truncate_detail(&m).to_string()),
        Stored::Failed(m) => ServerOpOutcome::Failed(truncate_detail(&m).to_string()),
        Stored::RootPasswordInRun => match read_secret(&paths.secrets.join(op_id.to_string())) {
            Ok(password) => ServerOpOutcome::RootPassword(password),
            Err(_) => ServerOpOutcome::Failed(PASSWORD_LOST.into()),
        },
    };
    write_ack(paths, op_id)?;
    Ok(Some(outcome))
}

/// Resultats prets et pas encore accuses.
pub fn ready_results_in(paths: &NodePaths) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = names(&paths.results)
        .iter()
        .filter_map(|n| id_of(n, ".json"))
        .filter(|id| fs::symlink_metadata(paths.requests.join(ack_name(*id))).is_err())
        .collect();
    ids.sort();
    ids
}

/// Tous les resultats prets ([`ready_results_in`] puis [`take_result_in`]) ;
/// un resultat illisible est passe (il sera retire par root).
pub fn take_ready() -> Vec<(Uuid, ServerOpOutcome)> {
    let paths = NodePaths::system();
    ready_results_in(&paths)
        .into_iter()
        .filter_map(|id| take_result_in(&paths, id).ok().flatten().map(|o| (id, o)))
        .collect()
}

fn write_ack(paths: &NodePaths, op_id: Uuid) -> io::Result<()> {
    match create_new(&paths.requests.join(ack_name(op_id)), 0o640) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Mot de passe en transit : fichier ordinaire, jamais suivi s'il est un
/// lien, lu dans un tampon efface.
fn read_secret(path: &Path) -> io::Result<Zeroizing<String>> {
    let mut file = open_read(path)?;
    let mut buf = Zeroizing::new([0u8; PASSWORD_LEN + 1]);
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..])? {
            0 => break,
            n => len += n,
        }
    }
    let bytes = &buf[..len];
    if len != PASSWORD_LEN || !bytes.iter().all(|b| PASSWORD_ALPHABET.contains(b)) {
        return Err(io::Error::other("mot de passe en transit invalide"));
    }
    let mut password = Zeroizing::new(String::with_capacity(PASSWORD_LEN));
    password.extend(bytes.iter().map(|&b| char::from(b)));
    Ok(password)
}

// --- cote root ---------------------------------------------------------------

/// Commande lancee par l'assistant : programme absolu, arguments fixes,
/// entree standard eventuelle (mot de passe, effacee a la liberation).
pub struct Cmd {
    /// Nom court pour les messages.
    pub label: &'static str,
    pub program: &'static str,
    pub args: Vec<String>,
    pub stdin: Option<Zeroizing<Vec<u8>>>,
    pub timeout: Duration,
    /// Unite transitoire nommee (`ciphera-nodeop-<op_id>-<etape>.service`),
    /// arretee par `systemctl stop` si le delai est depasse.
    pub unit: Option<String>,
}

/// `/etc/os-release` est un lien vers `../usr/lib/os-release` (ou
/// `/usr/lib/os-release`) sur Debian, Ubuntu et Fedora : seule cible suivie.
pub fn os_release_link_is_standard(target: &Path) -> bool {
    target == Path::new("../usr/lib/os-release") || target == Path::new("/usr/lib/os-release")
}

/// Lance les commandes ([`SystemRunner`] en production, un executeur
/// simule dans les tests). Une erreur est un texte court, sans secret.
pub trait Runner: Sync {
    fn run(&self, cmd: &Cmd) -> Result<(), String>;
}

/// Gestionnaire de paquets de la distribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageManager {
    Apt,
    Dnf,
}

/// Un passage de l'assistant.
pub struct Helper<'a> {
    pub paths: &'a NodePaths,
    pub runner: &'a dyn Runner,
    /// Attente de l'accuse de l'agent ([`ACK_WAIT`] en production).
    pub ack_wait: Duration,
}

/// Bilan d'un passage : demande traitee, autres demandes en attente,
/// journal (jamais un secret ni le contenu d'une demande).
#[derive(Debug, Default)]
pub struct PassReport {
    pub handled: Option<Uuid>,
    /// Entrees mises aux rejets pendant ce passage.
    pub rejected: usize,
    pub remaining: bool,
    pub log: Vec<String>,
}

impl Helper<'_> {
    /// Menage, puis une demande au plus.
    pub fn run_pass(&self) -> PassReport {
        let mut log = Vec::new();
        let mut rejected = 0;
        let (handled, remaining) = match self.pass(&mut log, &mut rejected) {
            Ok(r) => r,
            Err(e) => {
                log.push(e);
                (None, false)
            }
        };
        PassReport {
            handled,
            rejected,
            remaining,
            log,
        }
    }

    fn pass(
        &self,
        log: &mut Vec<String>,
        rejected: &mut usize,
    ) -> Result<(Option<Uuid>, bool), String> {
        let p = self.paths;
        let requests = match Pinned::open(&p.requests, p.agent_uid, 0) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((None, false)),
            Err(e) => {
                return Err(format!(
                    "dossier des demandes {} refuse : {e}",
                    p.requests.display()
                ));
            }
        };
        let results = ensure_root_dir(&p.results, 0o750, Some(p.agent_gid), p.root_uid)
            .map_err(|e| format!("dossier des resultats {} refuse : {e}", p.results.display()))?;
        let rejects = ensure_root_dir(&p.rejects, 0o700, None, p.root_uid)
            .map_err(|e| format!("dossier des rejets {} refuse : {e}", p.rejects.display()))?;

        // Menage : resultats accuses ou perimes, mot de passe laisse par un
        // passage interrompu, rejets les plus anciens.
        sweep(&requests, &results, log);
        if let Ok(secrets) = Pinned::open(&p.secrets, p.root_uid, 0o022) {
            for name in names(&secrets.base) {
                let _ = fs::remove_file(secrets.base.join(&name));
            }
        }
        prune_rejects(&rejects);

        // Demandes : `<uuid>.json` seulement ; un autre nom en `.json` (non
        // UTF-8 compris) relancerait le .path sans fin, il part aux rejets,
        // [`MAX_REJECTS_PER_PASS`] au plus par passage (le .path et
        // l'intervalle minimal entre passages bornent le rythme).
        let mut valid = Vec::new();
        let mut bad_left = false;
        for raw in raw_names(&requests.base) {
            let Some(name) = raw.to_str() else {
                if os_name_ends_with_json(&raw) {
                    if *rejected < MAX_REJECTS_PER_PASS {
                        log.push("demande au nom non UTF-8 : rejetee".into());
                        reject(&requests, &raw, &rejects, log);
                        *rejected += 1;
                    } else {
                        bad_left = true;
                    }
                }
                continue;
            };
            if name.starts_with('.') || !name.ends_with(".json") {
                continue;
            }
            match id_of(name, ".json") {
                Some(id) => valid.push(id),
                None if *rejected < MAX_REJECTS_PER_PASS => {
                    log.push("demande au nom invalide : rejetee".into());
                    reject(&requests, &raw, &rejects, log);
                    *rejected += 1;
                }
                None => bad_left = true,
            }
        }
        valid.sort();
        let Some(&id) = valid.first() else {
            return Ok((None, bad_left));
        };
        let remaining = valid.len() > 1 || bad_left;
        let name = request_name(id);

        let request = match read_request(&requests, &name, id, p) {
            Ok(r) => r,
            Err(why) => {
                log.push(format!("demande {id} rejetee : {why}"));
                reject(&requests, &name, &rejects, log);
                let refused =
                    Stored::Refused(format!("Demande illisible par l'assistant root : {why}."));
                if let Err(e) = write_result(&results, id, refused, p.agent_gid) {
                    log.push(format!("resultat de {id} non ecrit : {e}"));
                }
                return Ok((Some(id), remaining));
            }
        };
        // Consommee avant toute execution : jamais rejouee.
        fs::remove_file(requests.base.join(&name))
            .map_err(|e| format!("demande {id} non retiree, non executee : {e}"))?;

        if !is_node(p) {
            log.push(format!("demande {id} refusee : marqueur de noeud absent"));
            self.finish(&results, id, Stored::Refused(NOT_A_NODE.into()), log);
            return Ok((Some(id), remaining));
        }
        match self.authorize(&request, &results, log) {
            Ok(op) => {
                log.push(format!("demande {id} : {}", op_kind(&op)));
                self.execute(id, &op, &requests, &results, log);
            }
            Err(Some(outcome)) => self.finish(&results, id, outcome, log),
            // Rejeu d'un ordre dont le resultat attend l'agent : garde.
            Err(None) => {}
        }
        Ok((Some(id), remaining))
    }

    /// Ordre verifie avant toute execution : cle et serveur de
    /// [`TRUST_DIR`], signature, echeance, journal des ordres recus (une
    /// seule execution par `op_id`), action decodee, politique du serveur.
    /// `Err(None)` : rejeu d'un ordre dont le resultat est encore la (rien
    /// n'est reecrit).
    fn authorize(
        &self,
        req: &OpRequest,
        results: &Pinned,
        log: &mut Vec<String>,
    ) -> Result<ServerOp, Option<Stored>> {
        let p = self.paths;
        let id = req.op_id;
        let refuse = |log: &mut Vec<String>, why: String| {
            log.push(format!("demande {id} refusee : {why}"));
            Some(Stored::Failed(why))
        };
        let (trust_dir, trust) = load_trust(p).map_err(|why| refuse(log, why))?;
        let now = unix_now();
        let bytes = shared::opsig::verify(&trust.key, trust.server_id, now, &req.signed)
            .map_err(|e| refuse(log, format!("Ordre refusé par l'assistant root : {e}.")))?;
        match record_op(p, id, req.signed.not_after, now) {
            Ok(true) => {}
            Ok(false) => {
                if fs::symlink_metadata(results.base.join(request_name(id))).is_ok() {
                    log.push(format!("demande {id} : rejeu, resultat deja en attente"));
                    return Err(None);
                }
                return Err(refuse(
                    log,
                    "Ordre déjà reçu (rejeu) : refusé, non exécuté.".into(),
                ));
            }
            Err(e) => {
                return Err(refuse(
                    log,
                    format!("Journal des ordres reçus illisible ({e}) : ordre non exécuté."),
                ));
            }
        }
        let op = proto::decode_server_op(bytes)
            .map_err(|e| refuse(log, format!("Ordre signé illisible : {e}.")))?;
        // Decision de la politique du serveur (illisible comprise) : `Refused`,
        // pas une panne ; signature, rejeu, journal et decodage restent
        // `Failed`.
        let by_policy = |log: &mut Vec<String>, why: String| {
            log.push(format!("demande {id} refusee par la politique : {why}"));
            Some(Stored::Refused(why))
        };
        let allowed = read_policy(&trust_dir, p).map_err(|why| {
            by_policy(
                log,
                format!(
                    "Politique de ce serveur ({}) illisible : {why} ; toutes les actions sont \
                     refusées.",
                    p.trust.join(POLICY_FILE).display()
                ),
            )
        })?;
        let action = policy_name(&op);
        if let Some(allowed) = allowed
            && !allowed.contains(&action)
        {
            return Err(by_policy(
                log,
                format!(
                    "{action} : refusé par la politique de ce serveur ({}).",
                    p.trust.join(POLICY_FILE).display()
                ),
            ));
        }
        Ok(op)
    }

    fn finish(&self, results: &Pinned, id: Uuid, outcome: Stored, log: &mut Vec<String>) {
        if let Err(e) = write_result(results, id, outcome, self.paths.agent_gid) {
            log.push(format!("resultat de {id} non ecrit : {e}"));
        }
    }

    fn execute(
        &self,
        id: Uuid,
        op: &ServerOp,
        requests: &Pinned,
        results: &Pinned,
        log: &mut Vec<String>,
    ) {
        match op {
            ServerOp::Reboot => {
                // `Done` d'abord : apres le redemarrage, plus personne ne
                // repondrait. Le redemarrage attend que l'agent l'ait lu.
                self.finish(results, id, Stored::Done, log);
                if !wait_ack(requests, id, self.ack_wait.min(REBOOT_ACK_WAIT)) {
                    log.push(format!(
                        "{id} : resultat non lu par l'agent, redemarrage quand meme"
                    ));
                }
                let cmd = Cmd {
                    label: "systemctl reboot",
                    program: SYSTEMCTL,
                    args: vec!["reboot".into()],
                    stdin: None,
                    timeout: SHORT_TIMEOUT,
                    unit: None,
                };
                if let Err(e) = self.runner.run(&cmd) {
                    log.push(format!("{id} : redemarrage en echec : {e}"));
                }
            }
            ServerOp::SystemUpdate => {
                let outcome = match read_os_release(self.paths)
                    .and_then(|text| package_manager(&text))
                {
                    Err(why) => Stored::Refused(why),
                    Ok(pm) => match self.system_update(id, pm) {
                        Ok(()) => Stored::Done,
                        Err(e) => Stored::Failed(format!("Mise à jour du système en échec : {e}.")),
                    },
                };
                self.finish(results, id, outcome, log);
            }
            ServerOp::AgentUpdate { version } => {
                let outcome = if !valid_version(version) {
                    Stored::Refused("Version demandée invalide (vX.Y.Z attendu) : refusée.".into())
                } else {
                    self.agent_update(version, log)
                };
                self.finish(results, id, outcome, log);
            }
            ServerOp::SetSshKeys { keys } => {
                let checked = keys.iter().enumerate().try_for_each(|(i, k)| {
                    validate_ssh_key(k)
                        .map_err(|why| format!("Clé SSH n°{} refusée : {why}.", i + 1))
                });
                let outcome = match checked {
                    Err(why) => Stored::Refused(why),
                    Ok(()) => match self.write_authorized_keys(keys) {
                        Ok(()) => Stored::Done,
                        Err(o) => o,
                    },
                };
                self.finish(results, id, outcome, log);
            }
            ServerOp::ResetRootPassword => self.reset_root_password(id, requests, results, log),
        }
    }

    /// Mise a jour de Ciphera sur ce noeud, par `ciphera-updater.service` et
    /// son bac a sable (jamais en root complet) : root depose la version
    /// (deja validee) dans [`NODE_UPDATE_REQUEST`] du dossier d'etat de
    /// l'updater (root 0700, jamais cree ici), puis `systemctl start`
    /// attend la fin de l'unite oneshot. L'updater consomme la demande ;
    /// une demande restee (updater en echec avant lecture) est retiree.
    fn agent_update(&self, version: &str, log: &mut Vec<String>) -> Stored {
        let p = self.paths;
        let state = match Pinned::open(&p.updater_state, p.root_uid, 0o077) {
            Ok(d) => d,
            Err(e) => {
                log.push(format!(
                    "dossier de l'updater {} refuse : {e}",
                    p.updater_state.display()
                ));
                return Stored::Failed(format!(
                    "Mise à jour de l'agent impossible : dossier de l'updater absent ou \
                     invalide ({e})."
                ));
            }
        };
        let request = state.base.join(NODE_UPDATE_REQUEST);
        let tmp = state.base.join(format!(".{NODE_UPDATE_REQUEST}.tmp"));
        let _ = fs::remove_file(&tmp);
        let written = create_new(&tmp, 0o600)
            .and_then(|mut f| {
                f.write_all(format!("{version}\n").as_bytes())?;
                f.sync_all()
            })
            .and_then(|()| fs::rename(&tmp, &request))
            .and_then(|()| state.sync());
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Stored::Failed(format!(
                "Mise à jour de l'agent impossible : demande non écrite ({e})."
            ));
        }
        let cmd = Cmd {
            label: "systemctl start ciphera-updater.service",
            program: SYSTEMCTL,
            args: vec!["start".into(), UPDATER_SERVICE.into()],
            stdin: None,
            timeout: COMMAND_TIMEOUT,
            unit: None,
        };
        let ran = self.runner.run(&cmd);
        // Demande encore la : l'updater ne l'a pas lue (autre mise a jour en
        // cours, reprise seule...), rien n'a ete installe.
        let unread = fs::remove_file(&request).is_ok();
        match ran {
            Ok(()) if unread => Stored::Failed(
                "Mise à jour de l'agent non appliquée : demande non lue par l'updater \
                 (voir journalctl -u ciphera-updater)."
                    .into(),
            ),
            Ok(()) => Stored::Done,
            Err(e) => Stored::Failed(format!(
                "Mise à jour de l'agent en échec : {e} (voir journalctl -u ciphera-updater)."
            )),
        }
    }

    /// `apt-get update` puis `apt-get -y upgrade`, ou `dnf -y upgrade`, dans
    /// des unites transitoires (le bac a sable de l'assistant interdit
    /// l'ecriture du systeme), [`COMMAND_TIMEOUT`] pour l'ensemble.
    fn system_update(&self, id: Uuid, pm: PackageManager) -> Result<(), String> {
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        let left = || deadline.saturating_duration_since(Instant::now());
        let steps: Vec<(&'static str, Vec<&str>)> = match pm {
            PackageManager::Apt => vec![
                ("apt-get update", vec![APT_GET, "update"]),
                (
                    "apt-get upgrade",
                    vec![
                        APT_GET,
                        "-y",
                        "-o",
                        "Dpkg::Options::=--force-confdef",
                        "-o",
                        "Dpkg::Options::=--force-confold",
                        "upgrade",
                    ],
                ),
            ],
            PackageManager::Dnf => vec![("dnf upgrade", vec![DNF, "-y", "upgrade"])],
        };
        let env: &[&str] = match pm {
            PackageManager::Apt => &["DEBIAN_FRONTEND=noninteractive"],
            PackageManager::Dnf => &[],
        };
        for (n, (label, argv)) in steps.into_iter().enumerate() {
            let budget = left();
            if budget.is_zero() {
                return Err(format!("{label} : délai de 30 min dépassé"));
            }
            let cmd = transient(
                label,
                &unit_name(id, &(n + 1).to_string()),
                budget,
                false,
                env,
                &argv,
                None,
            );
            self.runner.run(&cmd)?;
        }
        Ok(())
    }

    /// Reecrit le bloc Ciphera de `/root/.ssh/authorized_keys` : dossier a
    /// root en 0700, fichier jamais suivi s'il est un lien, ecrit a cote en
    /// 0600 puis renomme ; le reste du fichier garde.
    fn write_authorized_keys(&self, keys: &[String]) -> Result<(), Stored> {
        let p = self.paths;
        let failed = |what: &str, e: io::Error| {
            Stored::Failed(format!("{what} ({}) : {e}.", p.ssh_dir.display()))
        };
        if let Err(e) = fs::symlink_metadata(&p.ssh_dir) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(failed("Dossier SSH de root illisible", e));
            }
            fs::create_dir_all(&p.ssh_dir).map_err(|e| failed("Dossier SSH de root absent", e))?;
        }
        let dir = Pinned::open(&p.ssh_dir, p.root_uid, 0)
            .map_err(|e| failed("Dossier SSH de root refusé", e))?;
        dir.set_mode(0o700)
            .map_err(|e| failed("Droits du dossier SSH de root", e))?;
        let file = dir.base.join(AUTHORIZED_KEYS);
        let existing = match fs::symlink_metadata(&file) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(Stored::Refused(
                    "/root/.ssh/authorized_keys est un lien symbolique : refusé.".into(),
                ));
            }
            Ok(m) if !m.is_file() => {
                return Err(Stored::Refused(
                    "/root/.ssh/authorized_keys n'est pas un fichier ordinaire : refusé.".into(),
                ));
            }
            Ok(_) => {
                let bytes = open_read(&file)
                    .and_then(|f| read_capped(f, MAX_AUTHORIZED_KEYS_BYTES))
                    .map_err(|e| failed("authorized_keys illisible", e))?;
                String::from_utf8(bytes).map_err(|_| {
                    Stored::Failed("authorized_keys n'est pas du texte UTF-8 : inchangé.".into())
                })?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(failed("authorized_keys illisible", e)),
        };
        let content = authorized_keys_with_block(&existing, keys);
        let tmp = dir.base.join(".authorized_keys.ciphera-new");
        let _ = fs::remove_file(&tmp);
        let written = create_new(&tmp, 0o600)
            .and_then(|mut f| {
                f.write_all(content.as_bytes())?;
                f.sync_all()
            })
            .and_then(|()| fs::rename(&tmp, &file))
            .and_then(|()| dir.sync());
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(failed("authorized_keys non écrit", e));
        }
        Ok(())
    }

    /// Mot de passe root : 24 caracteres de `SysRng`, applique par
    /// `chpasswd` sur son entree standard (jamais en argument), dans des
    /// tampons effaces a la liberation ; jamais journalise.
    ///
    /// Remise a l'agent : le resultat (dossier sous `/var/lib`, sur disque)
    /// n'annonce que `RootPasswordInRun`. Le mot de passe passe par un
    /// fichier de [`SECRETS_DIR`], sur `/run` (tmpfs, jamais ecrit sur
    /// disque), 0600 au compte de l'agent, dans un dossier de root ou
    /// l'agent ne peut rien creer. L'agent le lit une fois et depose son
    /// accuse ; root efface alors le fichier, ou au plus tard apres
    /// [`ACK_WAIT`] (le resultat devient un echec : mot de passe perdu,
    /// a refaire), et a chaque passage suivant. Un socket aurait evite le
    /// fichier, mais ce passage par tmpfs garde l'assistant sur les seules
    /// operations de fichiers deja verifiees (meme modele que les demandes).
    fn reset_root_password(
        &self,
        id: Uuid,
        requests: &Pinned,
        results: &Pinned,
        log: &mut Vec<String>,
    ) {
        let p = self.paths;
        let password = match generate_password() {
            Ok(pw) => pw,
            Err(e) => {
                self.finish(results, id, Stored::Failed(e), log);
                return;
            }
        };
        // Remise preparee AVANT chpasswd (dossier de root sur /run, fichier
        // 0600 vide donne a l'agent) : si elle est impossible, le mot de
        // passe root n'est pas change (jamais de console verrouillee par un
        // mot de passe que personne ne connait).
        let prepared =
            ensure_root_dir(&p.secrets, 0o750, Some(p.agent_gid), p.root_uid).and_then(|dir| {
                prepare_secret(&dir, id, p.agent_uid, p.agent_gid).map(|file| (dir, file))
            });
        let (secrets, mut handoff) = match prepared {
            Ok(ready) => ready,
            Err(e) => {
                log.push(format!("{id} : remise du mot de passe impossible : {e}"));
                self.finish(
                    results,
                    id,
                    Stored::Failed(format!(
                        "Mot de passe root inchangé : remise à l'agent impossible ({e})."
                    )),
                    log,
                );
                return;
            }
        };
        let secret_path = secrets.base.join(id.to_string());
        let mut input = Zeroizing::new(Vec::with_capacity(PASSWORD_LEN + 6));
        input.extend_from_slice(b"root:");
        input.extend_from_slice(password.as_bytes());
        input.push(b'\n');
        let cmd = transient(
            "chpasswd",
            &unit_name(id, "pw"),
            SHORT_TIMEOUT,
            true,
            &[],
            &[CHPASSWD],
            Some(input),
        );
        if let Err(e) = self.runner.run(&cmd) {
            drop(handoff);
            let _ = fs::remove_file(&secret_path);
            self.finish(
                results,
                id,
                Stored::Failed(format!("Mot de passe root inchangé : {e}.")),
                log,
            );
            return;
        }
        log.push(format!("{id} : mot de passe root change"));
        let handed = handoff
            .write_all(password.as_bytes())
            .and_then(|()| handoff.sync_all());
        drop(handoff);
        drop(password);
        if let Err(e) = handed {
            let _ = fs::remove_file(&secret_path);
            log.push(format!("{id} : mot de passe non remis : {e}"));
            self.finish(results, id, Stored::Failed(PASSWORD_LOST.into()), log);
            return;
        }
        self.finish(results, id, Stored::RootPasswordInRun, log);
        let acked = wait_ack(requests, id, self.ack_wait);
        let _ = fs::remove_file(&secret_path);
        if !acked {
            log.push(format!("{id} : mot de passe non lu par l'agent, efface"));
            self.finish(results, id, Stored::Failed(PASSWORD_LOST.into()), log);
        }
    }
}

/// Nature d'une action, pour le journal (jamais les cles ni la version).
fn op_kind(op: &ServerOp) -> &'static str {
    match op {
        ServerOp::Reboot => "redemarrage",
        ServerOp::SystemUpdate => "mise a jour du systeme",
        ServerOp::AgentUpdate { .. } => "mise a jour de l'agent",
        ServerOp::SetSshKeys { .. } => "cles SSH",
        ServerOp::ResetRootPassword => "mot de passe root",
    }
}

// --- ordres signes et politique -------------------------------------------------

/// Nom d'une action dans [`POLICY_FILE`].
pub fn policy_name(op: &ServerOp) -> &'static str {
    match op {
        ServerOp::Reboot => POLICY_ACTIONS[0],
        ServerOp::SystemUpdate => POLICY_ACTIONS[1],
        ServerOp::AgentUpdate { .. } => POLICY_ACTIONS[2],
        ServerOp::SetSshKeys { .. } => POLICY_ACTIONS[3],
        ServerOp::ResetRootPassword => POLICY_ACTIONS[4],
    }
}

/// Politique lue strictement : une action de [`POLICY_ACTIONS`] par ligne,
/// lignes vides et commentaires `#` admis ; tout autre contenu (nom
/// inconnu, blanc autour d'un nom, doublon) est une erreur. Vide : aucune
/// action permise.
pub fn parse_policy(text: &str) -> Result<Vec<&'static str>, String> {
    let mut allowed = Vec::new();
    for (n, line) in text.split('\n').enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(&action) = POLICY_ACTIONS.iter().find(|a| **a == line) else {
            return Err(format!("ligne {} : action inconnue", n + 1));
        };
        if allowed.contains(&action) {
            return Err(format!("ligne {} : action en double", n + 1));
        }
        allowed.push(action);
    }
    Ok(allowed)
}

/// Politique de [`TRUST_DIR`] : `None` (fichier absent) permet tout.
fn read_policy(trust: &Pinned, p: &NodePaths) -> Result<Option<Vec<&'static str>>, String> {
    let Some(bytes) = read_root_file(trust, POLICY_FILE, p.root_uid)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).map_err(|_| "pas du texte UTF-8".to_string())?;
    parse_policy(&text).map(Some)
}

/// Fichier de root d'un dossier de confiance epingle : `None` s'il est
/// absent ; refuse s'il est un lien, n'est pas un fichier ordinaire, n'est
/// pas a root, est modifiable par d'autres ou trop long.
fn read_root_file(dir: &Pinned, name: &str, root_uid: u32) -> Result<Option<Vec<u8>>, String> {
    let path = dir.base.join(name);
    match fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_symlink() => return Err(format!("{name} : lien symbolique")),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{name} : {e}")),
    }
    let file = open_read(&path).map_err(|e| format!("{name} : {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().map_err(|e| format!("{name} : {e}"))?;
        check_root_file(meta.uid(), meta.mode(), root_uid).map_err(|e| format!("{name} : {e}"))?;
    }
    #[cfg(not(unix))]
    let _ = root_uid;
    read_capped(file, MAX_TRUST_FILE_BYTES)
        .map(Some)
        .map_err(|e| format!("{name} : {e}"))
}

/// Fichier de confiance : a root (`root_uid`), non modifiable par le
/// groupe ni par les autres.
pub fn check_root_file(uid: u32, mode: u32, root_uid: u32) -> Result<(), &'static str> {
    if uid != root_uid {
        return Err("propriétaire autre que root");
    }
    if mode & 0o022 != 0 {
        return Err("modifiable par d'autres que root");
    }
    Ok(())
}

/// Cle de verification et serveur vise, lus dans [`TRUST_DIR`].
struct Trust {
    key: PublicKey,
    server_id: Uuid,
}

fn load_trust(p: &NodePaths) -> Result<(Pinned, Trust), String> {
    let dir = match Pinned::open(&p.trust, p.root_uid, 0o022) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(NO_OPS_KEY.into()),
        Err(e) => {
            return Err(format!(
                "Dossier de confiance {} refusé ({e}) : ordre non exécuté.",
                p.trust.display()
            ));
        }
    };
    let refused =
        |why: String| format!("Clé de signature des ordres refusée ({why}) : ordre non exécuté.");
    let key = read_root_file(&dir, OPS_PUB_FILE, p.root_uid)
        .map_err(refused)?
        .ok_or_else(|| NO_OPS_KEY.to_string())?;
    let key = std::str::from_utf8(&key)
        .ok()
        .and_then(PublicKey::parse)
        .ok_or_else(|| refused(format!("{OPS_PUB_FILE} malformé")))?;
    let server = read_root_file(&dir, SERVER_ID_FILE, p.root_uid)
        .map_err(refused)?
        .ok_or_else(|| refused(format!("{SERVER_ID_FILE} absent")))?;
    let server_id = std::str::from_utf8(&server)
        .ok()
        .and_then(|t| t.strip_suffix('\n'))
        .and_then(|t| id_of(t, ""))
        .ok_or_else(|| refused(format!("{SERVER_ID_FILE} malformé")))?;
    Ok((dir, Trust { key, server_id }))
}

/// Secondes Unix.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Note `op_id` dans le journal avant son execution : `Ok(false)` s'il y
/// est deja (rejeu). Les entrees echues depuis plus de [`MAX_CLOCK_SKEW`]
/// sont retirees (l'ordre est alors refuse comme expire). Journal reecrit
/// a cote puis renomme ; illisible, il refuse tout.
fn record_op(p: &NodePaths, id: Uuid, not_after: u64, now: u64) -> io::Result<bool> {
    let dir = ensure_root_dir(&p.journal, 0o700, None, p.root_uid)?;
    let path = dir.base.join(JOURNAL_FILE);
    let text = match open_read(&path) {
        Ok(file) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let meta = file.metadata()?;
                check_root_file(meta.uid(), meta.mode(), p.root_uid).map_err(io::Error::other)?;
            }
            String::from_utf8(read_capped(file, MAX_JOURNAL_BYTES)?)
                .map_err(|_| io::Error::other("journal non UTF-8"))?
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut entries = parse_journal(&text).ok_or_else(|| io::Error::other("journal malformé"))?;
    if entries.iter().any(|(seen, _)| *seen == id) {
        return Ok(false);
    }
    entries.retain(|(_, until)| until.saturating_add(MAX_CLOCK_SKEW.as_secs()) >= now);
    entries.push((id, not_after));
    let mut out = String::with_capacity(entries.len() * 56);
    for (seen, until) in &entries {
        out.push_str(&format!("{seen} {until}\n"));
    }
    let tmp = dir.base.join(format!(".{JOURNAL_FILE}.tmp"));
    let _ = fs::remove_file(&tmp);
    let written = create_new(&tmp, 0o600)
        .and_then(|mut f| {
            f.write_all(out.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, &path))
        .and_then(|()| dir.sync());
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.map(|()| true)
}

/// Lignes `<uuid> <echeance>` ; `None` au moindre ecart.
fn parse_journal(text: &str) -> Option<Vec<(Uuid, u64)>> {
    text.lines()
        .map(|line| {
            let (id, until) = line.split_once(' ')?;
            if until.is_empty() || !until.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some((id_of(id, "")?, until.parse().ok()?))
        })
        .collect()
}

/// Ecrit la confiance du noeud (`ciphera-agent join`, root) : dossier `dir`
/// (0755, cree sans suivre de lien, au compte courant), cle publique des
/// ordres et identifiant du serveur (0644), chacun ecrit a cote puis
/// renomme. Jamais donne au compte de l'agent.
pub fn write_trust(dir: &Path, key: &PublicKey, server_id: Uuid) -> io::Result<()> {
    let (uid, _) = current_ids();
    let pinned = ensure_root_dir(dir, 0o755, None, uid)?;
    write_root_file(
        &pinned,
        OPS_PUB_FILE,
        format!("{}\n", key.to_text()).as_bytes(),
    )?;
    write_root_file(&pinned, SERVER_ID_FILE, format!("{server_id}\n").as_bytes())
}

fn write_root_file(dir: &Pinned, name: &str, bytes: &[u8]) -> io::Result<()> {
    let tmp = dir.base.join(format!(".{name}.tmp"));
    let _ = fs::remove_file(&tmp);
    let written = create_new(&tmp, 0o644)
        .and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, dir.base.join(name)))
        .and_then(|()| dir.sync());
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Nom fixe de l'unite transitoire d'une etape d'une action :
/// `ciphera-nodeop-<op_id>-<etape>.service` (op_id en forme canonique,
/// etape choisie par l'assistant).
fn unit_name(id: Uuid, step: &str) -> String {
    format!("ciphera-nodeop-{id}-{step}.service")
}

/// Delai laisse a une unite transitoire pour s'arreter (SIGTERM, puis
/// SIGKILL par systemd).
const TRANSIENT_STOP_SECS: u64 = 90;

/// Commande dans une unite transitoire de systemd (`systemd-run --wait`),
/// nommee `unit` : lancee par PID 1, hors du bac a sable de l'assistant
/// (ecriture du systeme), arretee par systemd apres `budget`
/// (`RuntimeMaxSec=`) ; si le client `systemd-run` depasse ce delai,
/// l'assistant arrete l'unite elle-meme (`systemctl stop`), et
/// `ExecStopPost=` de ciphera-nodeop.service le fait si l'assistant est
/// tue.
fn transient(
    label: &'static str,
    unit: &str,
    budget: Duration,
    pipe: bool,
    env: &[&str],
    argv: &[&str],
    stdin: Option<Zeroizing<Vec<u8>>>,
) -> Cmd {
    let secs = budget.as_secs().clamp(1, COMMAND_TIMEOUT.as_secs());
    let mut args = vec![
        "--quiet".to_string(),
        "--wait".into(),
        "--collect".into(),
        format!("--unit={unit}"),
        format!("--description=Ciphera node-op : {label}"),
        format!("--property=RuntimeMaxSec={secs}"),
        format!("--property=TimeoutStopSec={TRANSIENT_STOP_SECS}"),
    ];
    if pipe {
        args.push("--pipe".into());
    }
    args.extend(env.iter().map(|e| format!("--setenv={e}")));
    args.push("--".into());
    args.extend(argv.iter().map(|a| a.to_string()));
    Cmd {
        label,
        program: SYSTEMD_RUN,
        args,
        stdin,
        timeout: budget,
        unit: Some(unit.to_string()),
    }
}

fn generate_password() -> Result<Zeroizing<String>, String> {
    let mut bytes = Zeroizing::new([0u8; PASSWORD_LEN]);
    SysRng
        .try_fill_bytes(bytes.as_mut())
        .map_err(|_| "Aléatoire du système indisponible : mot de passe inchangé.".to_string())?;
    let mut password = Zeroizing::new(String::with_capacity(PASSWORD_LEN));
    password.extend(
        bytes
            .iter()
            .map(|b| char::from(PASSWORD_ALPHABET[usize::from(b & 63)])),
    );
    Ok(password)
}

/// Fichier de remise vide, 0600, donne a l'agent ; le mot de passe y est
/// ecrit par le descripteur rendu, une fois `chpasswd` reussi.
fn prepare_secret(dir: &Pinned, id: Uuid, uid: u32, gid: u32) -> io::Result<File> {
    let path = dir.base.join(id.to_string());
    let _ = fs::remove_file(&path);
    let file = create_new(&path, 0o600)?;
    if let Err(e) = chown_file(&file, Some(uid), Some(gid)) {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    Ok(file)
}

/// Marqueur root `node` : fichier ordinaire (jamais un lien) de root, dont
/// la premiere ligne est `node`, comme `install.sh` et l'updater le lisent.
fn is_node(p: &NodePaths) -> bool {
    let Ok(meta) = fs::symlink_metadata(&p.role) else {
        return false;
    };
    #[cfg(unix)]
    let owned = {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == p.root_uid
    };
    #[cfg(not(unix))]
    let owned = true;
    meta.file_type().is_file()
        && owned
        && open_read(&p.role)
            .and_then(|f| read_capped(f, 4096))
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .is_some_and(|t| t.lines().next() == Some("node"))
}

fn read_request(
    requests: &Pinned,
    name: &str,
    id: Uuid,
    p: &NodePaths,
) -> Result<OpRequest, String> {
    let file = open_read(&requests.base.join(name))
        .map_err(|e| format!("ouverture refusee (lien symbolique ?) : {e}"))?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    check_request_file(&meta, p)?;
    let bytes = read_capped(file, MAX_REQUEST_BYTES).map_err(|e| e.to_string())?;
    let request = parse_request(&bytes)?;
    if request.op_id != id || request.signed.op_id != id {
        return Err("identifiant different du nom du fichier".into());
    }
    if !request.signed.within_bounds() {
        return Err("ordre trop long".into());
    }
    Ok(request)
}

/// Demande : fichier ordinaire du compte de l'agent, un seul lien, ni
/// executable ni inscriptible par d'autres, [`MAX_REQUEST_BYTES`] au plus.
fn check_request_file(meta: &fs::Metadata, p: &NodePaths) -> Result<(), String> {
    if !meta.is_file() {
        return Err("pas un fichier ordinaire".into());
    }
    if meta.len() > MAX_REQUEST_BYTES {
        return Err(format!("demande de plus de {MAX_REQUEST_BYTES} octets"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != p.agent_uid {
            return Err("proprietaire inattendu".into());
        }
        if meta.nlink() != 1 {
            return Err("plusieurs liens durs".into());
        }
        if meta.mode() & 0o7137 != 0 {
            return Err(format!("droits inattendus ({:o})", meta.mode() & 0o7777));
        }
    }
    #[cfg(not(unix))]
    let _ = p;
    Ok(())
}

/// Lit une demande : JSON, champs inconnus refuses.
pub fn parse_request(bytes: &[u8]) -> Result<OpRequest, String> {
    serde_json::from_slice(bytes).map_err(|_| "JSON invalide ou champ inconnu".to_string())
}

/// `^v\d+\.\d+\.\d+$` (9 chiffres au plus par nombre).
pub fn valid_version(v: &str) -> bool {
    let Some(rest) = v.strip_prefix('v') else {
        return false;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// `/etc/os-release`, ou `/usr/lib/os-release` s'il manque (os-release(5))
/// ou s'il est le lien standard des distributions vers ce fichier
/// ([`os_release_link_is_standard`]) ; aucun autre lien de `/etc` n'est
/// suivi. `/usr/lib/os-release` peut lui-meme etre un lien (variantes de
/// Fedora : `os.release.d/...`) : chemin entierement a root (`/usr`), il est
/// suivi. Dans tous les cas, le fichier ouvert doit etre, sur son
/// descripteur, un fichier ordinaire de root non modifiable par d'autres.
fn read_os_release(p: &NodePaths) -> Result<String, String> {
    let refused = |e: &dyn std::fmt::Display| {
        format!("Distribution inconnue (os-release illisible : {e}) : refusé.")
    };
    let file = match fs::symlink_metadata(&p.os_release) {
        Ok(m) if m.file_type().is_symlink() => {
            let target = fs::read_link(&p.os_release).map_err(|e| refused(&e))?;
            if !os_release_link_is_standard(&target) {
                return Err(refused(
                    &"lien vers un autre fichier que /usr/lib/os-release",
                ));
            }
            open_read_following(&p.usr_os_release)
        }
        Ok(_) => open_read(&p.os_release),
        Err(e) if e.kind() == io::ErrorKind::NotFound => open_read_following(&p.usr_os_release),
        Err(e) => return Err(refused(&e)),
    }
    .map_err(|e| refused(&e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().map_err(|e| refused(&e))?;
        if meta.uid() != p.root_uid || meta.mode() & 0o022 != 0 {
            return Err(refused(&"fichier hors de root ou modifiable par d'autres"));
        }
    }
    let bytes = read_capped(file, MAX_OS_RELEASE_BYTES).map_err(|e| refused(&e))?;
    String::from_utf8(bytes).map_err(|_| refused(&"pas du UTF-8"))
}

/// Gestionnaire de paquets d'apres `/etc/os-release`, lu strictement :
/// `CLE=valeur` (cle en majuscules), valeur nue ou entre guillemets sans
/// echappement, `ID` une seule fois. `debian` et `ubuntu` : apt ;
/// `fedora` : dnf ; toute autre distribution (meme derivee) est refusee.
pub fn package_manager(os_release: &str) -> Result<PackageManager, String> {
    let unreadable = |n: usize| format!("/etc/os-release illisible (ligne {n}) : refusé.");
    let mut id: Option<&str> = None;
    for (n, line) in os_release.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let (key, value) = t.split_once('=').ok_or_else(|| unreadable(n + 1))?;
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(unreadable(n + 1));
        }
        let value = unquote(value).ok_or_else(|| unreadable(n + 1))?;
        if key == "ID" {
            if id.is_some() {
                return Err(unreadable(n + 1));
            }
            id = Some(value);
        }
    }
    let unknown = |what: &str| {
        format!(
            "Distribution {what} non prise en charge : mise à jour du système possible sur \
             Debian, Ubuntu ou Fedora seulement."
        )
    };
    let id = id.ok_or_else(|| unknown("inconnue"))?;
    if id.is_empty()
        || !id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
    {
        return Err(unknown("inconnue"));
    }
    match id {
        "debian" | "ubuntu" => Ok(PackageManager::Apt),
        "fedora" => Ok(PackageManager::Dnf),
        other => Err(unknown(other)),
    }
}

fn unquote(value: &str) -> Option<&str> {
    let inner = match value.as_bytes().first() {
        Some(q @ (b'"' | b'\'')) => {
            let q = char::from(*q);
            value.strip_prefix(q)?.strip_suffix(q)?
        }
        _ => {
            if value.contains(char::is_whitespace) {
                return None;
            }
            value
        }
    };
    (!inner.contains(['"', '\'', '\\', '$', '`'])).then_some(inner)
}

/// Texte d'une issue borne a [`MAX_OUTCOME_TEXT`] octets, coupe sur une
/// frontiere de caractere.
pub fn truncate_detail(text: &str) -> &str {
    if text.len() <= MAX_OUTCOME_TEXT {
        return text;
    }
    let mut end = MAX_OUTCOME_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

// --- cles SSH ----------------------------------------------------------------

/// Cle publique SSH admise dans `authorized_keys` : une seule ligne
/// `<type> <base64> [commentaire]`, type `ssh-ed25519`,
/// `ecdsa-sha2-nistp256/384/521` ou `ssh-rsa` (3072 bits au moins), aucune
/// option avant le type, base64 dont le contenu (type interne, tailles) est
/// celui du type annonce, aucun caractere de controle ni de mise en forme.
pub fn validate_ssh_key(line: &str) -> Result<(), &'static str> {
    if line.is_empty() || line.len() > MAX_SSH_KEY_LEN {
        return Err("clé vide ou trop longue");
    }
    if line.chars().any(forbidden_char) {
        return Err("caractère de contrôle, de mise en forme ou retour à la ligne");
    }
    let mut parts = line.splitn(3, ' ');
    let kind = parts.next().unwrap_or("");
    if !KEY_TYPES.contains(&kind) {
        return Err("type de clé non admis, ou options avant le type");
    }
    let b64 = parts.next().ok_or("clé incomplète")?;
    let blob = STANDARD.decode(b64).map_err(|_| "base64 invalide")?;
    check_blob(kind, &blob)
}

fn forbidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
        )
}

/// Lecteur des chaines `uint32 + octets` du format de cle d'OpenSSH.
struct Blob<'a>(&'a [u8]);

impl<'a> Blob<'a> {
    fn string(&mut self) -> Result<&'a [u8], &'static str> {
        const BAD: &str = "contenu de la clé tronqué";
        let (len, rest) = self.0.split_first_chunk::<4>().ok_or(BAD)?;
        let len = usize::try_from(u32::from_be_bytes(*len)).map_err(|_| BAD)?;
        if rest.len() < len {
            return Err(BAD);
        }
        let (s, rest) = rest.split_at(len);
        self.0 = rest;
        Ok(s)
    }
}

fn check_blob(kind: &str, blob: &[u8]) -> Result<(), &'static str> {
    let mut b = Blob(blob);
    if b.string()? != kind.as_bytes() {
        return Err("type interne différent du type annoncé");
    }
    match kind {
        "ssh-ed25519" => {
            if b.string()?.len() != 32 {
                return Err("clé ed25519 invalide");
            }
        }
        "ssh-rsa" => {
            let e = b.string()?;
            let n = b.string()?;
            if e.is_empty() || e.len() > 8 || n.first().is_some_and(|x| x & 0x80 != 0) {
                return Err("clé RSA invalide");
            }
            if rsa_bits(n) < MIN_RSA_BITS {
                return Err("clé RSA de moins de 3072 bits");
            }
        }
        _ => {
            let curve = kind.strip_prefix("ecdsa-sha2-").unwrap_or("");
            if b.string()? != curve.as_bytes() {
                return Err("courbe différente du type annoncé");
            }
            let point = b.string()?;
            let want = match curve {
                "nistp256" => 65,
                "nistp384" => 97,
                _ => 133,
            };
            if point.len() != want || point[0] != 4 {
                return Err("clé ECDSA invalide");
            }
        }
    }
    if !b.0.is_empty() {
        return Err("octets en trop dans la clé");
    }
    Ok(())
}

fn rsa_bits(n: &[u8]) -> usize {
    let start = n.iter().position(|&x| x != 0).unwrap_or(n.len());
    let n = &n[start..];
    match n.first() {
        None => 0,
        Some(&top) => (n.len() - 1) * 8 + (8 - top.leading_zeros() as usize),
    }
}

/// `existing` sans le bloc `# BEGIN CIPHERA` ... `# END CIPHERA` (ni un
/// marqueur orphelin, seul retire : aucune ligne de l'administrateur n'est
/// perdue), puis le nouveau bloc en fin de fichier s'il y a des cles.
pub fn authorized_keys_with_block(existing: &str, keys: &[String]) -> String {
    let lines: Vec<&str> = existing.lines().collect();
    let mut out = String::with_capacity(existing.len() + 64);
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line == BEGIN {
            match lines[i + 1..].iter().position(|l| *l == END) {
                Some(end) => i += end + 2,
                None => i += 1,
            }
            continue;
        }
        i += 1;
        if line == END {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !keys.is_empty() {
        out.push_str(BEGIN);
        out.push('\n');
        for k in keys {
            out.push_str(k);
            out.push('\n');
        }
        out.push_str(END);
        out.push('\n');
    }
    out
}

// --- fichiers ----------------------------------------------------------------

fn request_name(id: Uuid) -> String {
    format!("{id}.json")
}

fn ack_name(id: Uuid) -> String {
    format!("{id}.ack")
}

/// Identifiant d'un nom `<uuid><suffix>`, en forme canonique seulement.
fn id_of(name: &str, suffix: &str) -> Option<Uuid> {
    let stem = name.strip_suffix(suffix)?;
    let id = Uuid::parse_str(stem).ok()?;
    (id.hyphenated().to_string() == stem).then_some(id)
}

/// Noms des entrees d'un dossier (UTF-8 seulement), vide s'il est illisible.
fn names(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Noms bruts des entrees d'un dossier (non UTF-8 compris).
fn raw_names(dir: &Path) -> Vec<std::ffi::OsString> {
    fs::read_dir(dir)
        .map(|rd| rd.filter_map(Result::ok).map(|e| e.file_name()).collect())
        .unwrap_or_default()
}

/// Nom (non UTF-8) termine par `.json` : ce que voit le `PathExistsGlob`.
fn os_name_ends_with_json(name: &std::ffi::OsStr) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().ends_with(b".json")
    }
    #[cfg(not(unix))]
    {
        name.to_string_lossy().ends_with(".json")
    }
}

/// Dossier ouvert sans suivre de lien, proprietaire verifie sur le
/// descripteur ; `base` (`/proc/self/fd/<n>` sous Unix) designe ce dossier
/// meme s'il est ensuite deplace ou remplace.
struct Pinned {
    #[cfg(unix)]
    dir: File,
    base: PathBuf,
}

impl Pinned {
    /// `forbidden` : bits de droits refuses (`0o022` : inscriptible par
    /// d'autres).
    #[cfg_attr(not(unix), allow(unused_variables))]
    fn open(path: &Path, owner: u32, forbidden: u32) -> io::Result<Pinned> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            let flags = rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW;
            let dir = fs::OpenOptions::new()
                .read(true)
                .custom_flags(flags.bits() as i32)
                .open(path)?;
            let meta = dir.metadata()?;
            if !meta.is_dir() {
                return Err(io::Error::other("pas un dossier"));
            }
            if meta.uid() != owner {
                return Err(io::Error::other("proprietaire inattendu"));
            }
            if meta.mode() & forbidden != 0 {
                return Err(io::Error::other("droits trop ouverts"));
            }
            let base = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
            Ok(Pinned { dir, base })
        }
        #[cfg(not(unix))]
        {
            if !fs::symlink_metadata(path)?.is_dir() {
                return Err(io::Error::other("pas un dossier"));
            }
            Ok(Pinned {
                base: path.to_path_buf(),
            })
        }
    }

    #[cfg_attr(not(unix), allow(unused_variables))]
    fn set_mode(&self, mode: u32) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            self.dir.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        self.dir.sync_all()?;
        Ok(())
    }
}

/// Dossier de root (cree s'il manque, parent existant), droits et groupe
/// remis par descripteur.
fn ensure_root_dir(
    path: &Path,
    mode: u32,
    group: Option<u32>,
    root_uid: u32,
) -> io::Result<Pinned> {
    // Cree directement avec ses droits (le umask ne peut qu'en retirer) ;
    // un lien deja la donne `AlreadyExists`, puis un refus a l'ouverture.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(mode);
    }
    match builder.create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let dir = Pinned::open(path, root_uid, 0o022)?;
    dir.set_mode(mode)?;
    #[cfg(unix)]
    if group.is_some() {
        std::os::unix::fs::fchown(&dir.dir, None, group)?;
    }
    #[cfg(not(unix))]
    let _ = group;
    Ok(dir)
}

/// Resultats accuses (et leurs accuses), resultats et fichiers temporaires
/// perimes.
fn sweep(requests: &Pinned, results: &Pinned, log: &mut Vec<String>) {
    for name in names(&requests.base) {
        if let Some(id) = id_of(&name, ".ack") {
            let _ = fs::remove_file(results.base.join(request_name(id)));
            let _ = fs::remove_file(requests.base.join(&name));
        }
    }
    let now = SystemTime::now();
    for name in names(&results.base) {
        let path = results.base.join(&name);
        let old = fs::symlink_metadata(&path)
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > RESULT_TTL));
        if old {
            log.push("resultat jamais lu retire".into());
            let _ = fs::remove_file(path);
        }
    }
}

/// Rejets : retire ceux de plus de [`REJECT_TTL`] (ou au nom illisible),
/// puis les plus anciens au-dela de [`MAX_REJECTS`] ; dossiers compris.
fn prune_rejects(rejects: &Pinned) {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut kept = Vec::new();
    for raw in raw_names(&rejects.base) {
        let secs = raw
            .to_str()
            .and_then(|n| n.get(..12))
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u64>().ok());
        match secs {
            Some(s) if now.saturating_sub(s) <= REJECT_TTL.as_secs() => kept.push(raw),
            _ => remove_entry(&rejects.base.join(&raw)),
        }
    }
    kept.sort();
    let excess = kept.len().saturating_sub(MAX_REJECTS);
    for raw in kept.into_iter().take(excess) {
        remove_entry(&rejects.base.join(raw));
    }
}

/// Retire un fichier, un lien ou un dossier entier (sans suivre de lien).
fn remove_entry(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// Deplace une demande dans les rejets sous un nom choisi par root (sinon
/// la retire) : le .path ne la revoit plus.
fn reject(
    requests: &Pinned,
    name: impl AsRef<std::ffi::OsStr>,
    rejects: &Pinned,
    log: &mut Vec<String>,
) {
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dest = rejects.base.join(format!("{secs:012}-{}", Uuid::new_v4()));
    let from = requests.base.join(name.as_ref());
    if let Err(e) = fs::rename(&from, &dest) {
        log.push(format!("rejet non deplace ({e}) : retire"));
        remove_entry(&from);
    }
}

fn write_result(results: &Pinned, id: Uuid, outcome: Stored, gid: u32) -> io::Result<()> {
    let outcome = match outcome {
        Stored::Refused(m) => Stored::Refused(truncate_detail(&m).to_string()),
        Stored::Failed(m) => Stored::Failed(truncate_detail(&m).to_string()),
        other => other,
    };
    let json =
        serde_json::to_vec(&StoredResult { op_id: id, outcome }).map_err(io::Error::other)?;
    let tmp = results.base.join(format!(".{id}.json.tmp"));
    let _ = fs::remove_file(&tmp);
    let mut file = create_new(&tmp, 0o640)?;
    chown_file(&file, None, Some(gid))?;
    file.write_all(&json)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, results.base.join(request_name(id)))?;
    results.sync()
}

/// Attend `<id>.ack` dans le dossier des demandes.
fn wait_ack(requests: &Pinned, id: Uuid, wait: Duration) -> bool {
    let ack = requests.base.join(ack_name(id));
    let start = Instant::now();
    loop {
        if fs::symlink_metadata(&ack).is_ok() {
            return true;
        }
        if start.elapsed() >= wait {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Fichier nouveau (jamais un lien suivi), droits exacts quel que soit le
/// umask.
fn create_new(path: &Path, mode: u32) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        opts.mode(mode)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        let file = opts.open(path)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        opts.open(path)
    }
}

/// Ouvre en lecture sans suivre de lien ni bloquer (FIFO).
fn open_read(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("pas un fichier ordinaire"));
        }
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() {
            return Err(io::Error::other("pas un fichier ordinaire"));
        }
        File::open(path)
    }
}

/// Ouvre en lecture en suivant les liens (chemins entierement a root
/// seulement), sans bloquer ; fichier ordinaire exige sur le descripteur.
fn open_read_following(path: &Path) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("pas un fichier ordinaire"));
    }
    Ok(file)
}

fn read_capped(file: File, cap: u64) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    file.take(cap + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > cap {
        return Err(io::Error::other("fichier trop long"));
    }
    Ok(buf)
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn chown_file(file: &File, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
    #[cfg(unix)]
    std::os::unix::fs::fchown(file, uid, gid)?;
    Ok(())
}

// --- execution reelle ----------------------------------------------------------

/// Executeur de production : programme absolu, environnement vide (`PATH`
/// fixe), dossier `/`, chef de son propre groupe de processus ; apres
/// `timeout`, SIGKILL au groupe puis, si [`Cmd::unit`] est donne,
/// `systemctl stop` de l'unite transitoire. Sorties vers le journal de
/// l'unite.
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, cmd: &Cmd) -> Result<(), String> {
        run_system(cmd)
    }
}

#[cfg(unix)]
fn run_system(cmd: &Cmd) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let label = cmd.label;
    let mut command = Command::new(cmd.program);
    command
        .args(&cmd.args)
        .env_clear()
        .env("PATH", CHILD_PATH)
        .current_dir("/")
        .stdin(if cmd.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .process_group(0);
    let mut child = command
        .spawn()
        .map_err(|e| format!("{label} : lancement impossible ({e})"))?;
    if let (Some(input), Some(mut pipe)) = (&cmd.stdin, child.stdin.take()) {
        let written = pipe.write_all(input);
        drop(pipe);
        if let Err(e) = written {
            kill_group(&child);
            let _ = child.wait();
            return Err(format!("{label} : entree standard ({e})"));
        }
    }
    let deadline = Instant::now() + cmd.timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return match status.code() {
                    Some(0) => Ok(()),
                    Some(code) => Err(format!("{label} : code {code}")),
                    None => Err(format!("{label} : arrete par un signal")),
                };
            }
            Ok(None) if Instant::now() >= deadline => {
                kill_group(&child);
                let _ = child.wait();
                stop_unit(cmd);
                return Err(format!(
                    "{label} : delai de {} s depasse, arrete",
                    cmd.timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => {
                kill_group(&child);
                let _ = child.wait();
                stop_unit(cmd);
                return Err(format!("{label} : {e}"));
            }
        }
    }
}

/// Unite transitoire : tuer le client `systemd-run` ne l'arrete pas ; on
/// l'arrete par son nom fixe (argv fixe, sans shell).
#[cfg(unix)]
fn stop_unit(cmd: &Cmd) {
    use std::process::{Command, Stdio};
    let Some(unit) = &cmd.unit else { return };
    let stopped = Command::new(SYSTEMCTL)
        .args(["stop", "--", unit.as_str()])
        .env_clear()
        .env("PATH", CHILD_PATH)
        .current_dir("/")
        .stdin(Stdio::null())
        .status();
    if !stopped.is_ok_and(|s| s.success()) {
        eprintln!("ciphera-agent node-op : arret de {unit} impossible");
    }
}

#[cfg(unix)]
fn kill_group(child: &std::process::Child) {
    if let Some(pid) = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

#[cfg(not(unix))]
fn run_system(cmd: &Cmd) -> Result<(), String> {
    Err(format!("{} : Linux seulement", cmd.label))
}

/// Mode `ciphera-agent node-op` (root, `ciphera-nodeop.service`) : un
/// passage, puis sortie ; `None` pour tout autre mode.
pub fn cli_main(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some("node-op") {
        return None;
    }
    if args.len() != 2 {
        eprintln!("ciphera-agent node-op : aucun argument attendu");
        return Some(2);
    }
    if !shared::owner::running_as_root() {
        eprintln!("ciphera-agent node-op : root exige (unite ciphera-nodeop.service)");
        return Some(1);
    }
    let paths = NodePaths::system();
    if paths.agent_uid == u32::MAX {
        eprintln!("ciphera-agent node-op : compte {AGENT_ACCOUNT} introuvable");
        return Some(1);
    }
    let started = Instant::now();
    let report = Helper {
        paths: &paths,
        runner: &SystemRunner,
        ack_wait: ACK_WAIT,
    }
    .run_pass();
    for line in &report.log {
        eprintln!("ciphera-agent node-op : {line}");
    }
    // Intervalle minimal aussi apres des rejets : un flot de noms invalides
    // ne fait pas tourner le .path a pleine vitesse.
    if (report.handled.is_some() || report.rejected > 0)
        && let Some(rest) = MIN_PASS_INTERVAL.checked_sub(started.elapsed())
    {
        std::thread::sleep(rest);
    }
    Some(0)
}
