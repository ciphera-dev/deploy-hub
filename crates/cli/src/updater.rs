//! Updater de Ciphera : `ciphera-cli updater`, lance en root par l'unite
//! oneshot `ciphera-updater.service`, elle-meme declenchee par
//! `ciphera-updater.path` quand le plan de controle depose une demande
//! (`/var/lib/ciphera/update-request.json`, `POST /api/system/update`).
//!
//! Ordre des operations (rien ne change sur la machine avant l'etape 5) :
//! 1. demande lue puis retiree (consommee une seule fois) ; HMAC (cle
//!    `/etc/ciphera/update-hmac.key`, creee `root:ciphera 0640` si elle
//!    manque ; jamais l'identite age `age.key`) et fraicheur verifies ; toute
//!    version inferieure ou egale a la version installee est refusee. Un
//!    retour en arriere ne passe que par `--allow-downgrade`, en ligne de
//!    commande (root) : jamais par une demande ;
//! 2. verrou exclusif `flock` sur `/run/ciphera/update.lock` : deux mises a
//!    jour ne tournent jamais ensemble (la seconde attend, puis relit la
//!    version installee). La reprise (`--recover`) n'attend jamais : verrou
//!    tenu, elle s'arrete aussitot avec succes ;
//! 3. reprise : une mise a jour interrompue (journal present) est annulee,
//!    fichiers precedents remis en place, et base restauree si la nouvelle
//!    version a pu tourner. Au demarrage de la machine,
//!    `ciphera-updater-recover.service` (`ciphera-cli updater --recover`,
//!    avant les services de Ciphera) fait cette reprise seule ;
//! 4. telechargement (borne en taille et en duree : [`ARCHIVE_LIMIT`],
//!    [`METADATA_LIMIT`]) et verification : `SHA256SUMS` signe minisign (cle
//!    integree, `install/ciphera.pub`), SHA-256 de l'archive, contenu de
//!    l'archive, puis outils tiers (railpack, buildctl, mise) d'apres le
//!    manifeste `tools.manifest` de la nouvelle release (empreintes
//!    epinglees par son `install.sh`), chacun verifie par SHA-256 ;
//! 5. `pg_dump` du conteneur `ciphera-postgres` vers
//!    `/var/backups/ciphera/<ts>.sql.zst` (les 5 dernieres sont gardees) ;
//! 6. remplacement : copies des fichiers actuels et journal ecrits d'abord,
//!    nouveaux fichiers prepares a cote des anciens (`.<nom>.ciphera-new`),
//!    puis renommes un par un (jamais de binaire a moitie ecrit) ;
//! 7. redemarrage des services et attente de `GET /api/health` (60 s) ;
//!    sans reponse : services arretes, fichiers precedents remis, base
//!    restauree depuis la sauvegarde de l'etape 5 (la nouvelle version a pu
//!    la migrer ; ce qui a ete ecrit depuis la sauvegarde, au plus la duree
//!    de la mise a jour, est perdu), puis nouveau redemarrage.
//!
//! Demande du panneau : chaque etape est ecrite dans
//! `/var/lib/ciphera/update-status.json` (`root:ciphera 0640`, ecriture
//! atomique), puis l'issue (`done`, `rolled_back` ou `refused`, avec une
//! cause courte) ; une execution interrompue est notee a la reprise
//! suivante. Un retour arriere qui n'aboutit pas (restauration en echec,
//! journal garde) est note `failed` : intervention necessaire, jamais
//! `rolled_back`. Le panneau suit ce fichier pendant la mise a jour.
//!
//! Retour a une version anterieure : `--version vX.Y.Z --allow-downgrade
//! --restore-db <sauvegarde>`, en root ; la base est remise a la sauvegarde
//! donnee avant le demarrage de l'ancien binaire. La sauvegarde doit etre
//! dans `/var/backups/ciphera` avec sa fiche (`<ts>.meta.json` : version et
//! derniere migration appliquee), prise sous la version visee, avec les
//! migrations de cette release.
//!
//! Une sauvegarde n'est jamais restauree sans etre verifiee d'abord :
//! decompressee entierement dans un fichier root, fin de `pg_dump` presente
//! (`-- PostgreSQL database dump complete`), puis rejouee par `psql` dans
//! une seule transaction (`ON_ERROR_STOP`). En cas d'echec, aucun `DROP`
//! n'est valide.
//!
//! Configuration : `/etc/ciphera-updater/updater.env` (root, voir
//! [`config`]), jamais `/etc/ciphera/ciphera.env` (fichier du service, dans
//! un dossier du service). Programmes lances par chemin absolu, environnement vide.
//!
//! Les appels au systeme (telechargement, pg_dump, systemctl, healthcheck)
//! passent par [`System`] : [`host::Host`] en production, un systeme simule
//! dans les tests.

pub mod config;
pub mod host;
mod release;

use std::cell::Cell;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shared::update::status::{STATUS_FILE, UpdateState, UpdateStatus, read_status, write_status};
use shared::update::{
    KEY_FILE, KeyError, MAX_REQUEST_BYTES, REQUEST_FILE, RequestKey, UpdateRequest, Version,
};

/// Binaires de la release (`bin/` de l'archive), installes dans `bin_dir`.
pub const BINARIES: [&str; 4] = ["ciphera", "ciphera-agent", "ciphera-proxy", "ciphera-cli"];
/// Unites systemd livrees par v0.1 (`deploy/systemd/`). L'updater installe
/// les unites de l'archive signee de la version visee ([`is_unit_name`]) et
/// les note dans le registre [`UNITS_FILE`] ; il n'active que les nouvelles
/// (section `[Install]`) et ne desactive puis retire que les unites du
/// registre absentes de l'archive. Sans registre (installation anterieure),
/// le registre vaut cette liste.
pub const UNITS: [&str; 11] = [
    "ciphera.service",
    "ciphera-proxy.socket",
    "ciphera-proxy.service",
    "ciphera-agent.service",
    "ciphera-updater.service",
    "ciphera-updater.path",
    "ciphera-updater-recover.service",
    "ciphera-egress-check.service",
    "ciphera-egress-check.timer",
    "ciphera-certsign.service",
    "ciphera-certsign.path",
];
/// Unites exigees dans toute archive : le plan de controle et la chaine de
/// mise a jour (sans elles, plus aucune mise a jour possible).
pub const REQUIRED_UNITS: [&str; 4] = [
    "ciphera.service",
    "ciphera-updater.service",
    "ciphera-updater.path",
    "ciphera-updater-recover.service",
];
/// Dossiers des sockets (`systemd/` de l'archive, installe dans `tmpfiles`).
pub const TMPFILES: &str = "ciphera.tmpfiles.conf";

/// Serveur distant (role [`Role::Node`]) : binaires installes, jamais
/// `ciphera` (plan de controle).
pub const NODE_BINARIES: [&str; 3] = ["ciphera-agent", "ciphera-proxy", "ciphera-cli"];
/// Unites du seul plan de controle : jamais installees ni demarrees sur un
/// serveur distant.
pub const CONTROL_ONLY_UNITS: [&str; 3] = [
    "ciphera.service",
    "ciphera-certsign.service",
    "ciphera-certsign.path",
];
/// Unites du seul serveur distant (assistant root `ciphera-agent node-op`) :
/// jamais installees sur le plan de controle.
pub const NODE_ONLY_UNITS: [&str; 2] = ["ciphera-nodeop.service", "ciphera-nodeop.path"];
/// Unites exigees dans l'archive pour un serveur distant : l'agent et la
/// chaine de mise a jour du noeud (assistant root, updater, reprise).
pub const NODE_REQUIRED_UNITS: [&str; 5] = [
    "ciphera-agent.service",
    "ciphera-updater.service",
    "ciphera-updater-recover.service",
    "ciphera-nodeop.service",
    "ciphera-nodeop.path",
];
/// Dossiers des sockets d'un serveur distant (sans PostgreSQL ni compte du
/// plan de controle), installes sous le meme nom que [`TMPFILES`].
pub const NODE_TMPFILES: &str = "ciphera-node.tmpfiles.conf";
/// Surcharge du proxy d'un serveur distant (`systemd/` de l'archive) : coupe
/// la redirection des hotes IP vers l'acces direct du panneau, absent d'un
/// noeud (`CIPHERA_PROXY_PANEL_REDIRECT=off`). Jamais une unite du registre.
pub const NODE_PROXY_DROPIN: &str = "ciphera-proxy-node.conf";
/// Destination de [`NODE_PROXY_DROPIN`] sous [`Paths::unit_dir`] (comme
/// `install.sh`), root 0644.
pub const NODE_PROXY_DROPIN_DEST: &str = "ciphera-proxy.service.d/10-node.conf";

/// Role de la machine, lu dans le marqueur root [`Paths::role`] (pose par
/// `install.sh --join`), jamais dans `agent.env`, que le compte de l'agent
/// peut ecrire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Serveur du plan de controle (pas de marqueur).
    Control,
    /// Serveur distant : agent, proxy, assistant root ; ni plan de
    /// controle, ni base, ni signataire de la CA.
    Node,
}

impl Role {
    /// Binaires installes.
    pub fn binaries(self) -> &'static [&'static str] {
        match self {
            Role::Control => &BINARIES,
            Role::Node => &NODE_BINARIES,
        }
    }

    /// Unites exigees dans l'archive.
    pub fn required_units(self) -> &'static [&'static str] {
        match self {
            Role::Control => &REQUIRED_UNITS,
            Role::Node => &NODE_REQUIRED_UNITS,
        }
    }

    /// Fichier tmpfiles de l'archive installe dans [`Paths::tmpfiles`].
    pub fn tmpfiles(self) -> &'static str {
        match self {
            Role::Control => TMPFILES,
            Role::Node => NODE_TMPFILES,
        }
    }

    /// Surcharges systemd exigees dans l'archive et installees pour ce role :
    /// (fichier de `systemd/`, destination sous [`Paths::unit_dir`]).
    pub fn dropins(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Role::Control => &[],
            Role::Node => &[(NODE_PROXY_DROPIN, NODE_PROXY_DROPIN_DEST)],
        }
    }

    /// L'unite `unit` de l'archive est-elle installee sur ce role ?
    pub fn installs_unit(self, unit: &str) -> bool {
        match self {
            Role::Control => !NODE_ONLY_UNITS.contains(&unit),
            Role::Node => !CONTROL_ONLY_UNITS.contains(&unit),
        }
    }
}
/// Profil AppArmor de buildkitd (`apparmor/` de l'archive, variante
/// AppArmor 4), installe sous ce nom dans `/etc/apparmor.d` ; remplace s'il
/// est installe (`install.sh` ne le pose que la ou AppArmor est actif).
pub const APPARMOR_PROFILE: &str = "ciphera-buildkitd";
/// Variante AppArmor 3 du meme profil (`apparmor/` de l'archive), installee
/// sous le nom [`APPARMOR_PROFILE`] quand `apparmor_parser` est en version 3.
pub const APPARMOR_PROFILE_ABI3: &str = "ciphera-buildkitd.abi3";
/// Services de Ciphera surveilles apres le redemarrage.
pub const SERVICES: [&str; 3] = [
    "ciphera.service",
    "ciphera-proxy.service",
    "ciphera-agent.service",
];
/// Delai laisse au panneau pour repondre apres le redemarrage.
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(60);
/// Fenetre pendant laquelle les services relances doivent rester actifs,
/// sans redemarrage automatique (service qui plante en boucle).
pub const SETTLE_WINDOW: Duration = Duration::from_secs(15);

/// Bornes d'un telechargement : au-dela de `max_bytes` octets ou de
/// `max_time` (nouveaux essais compris), il est abandonne et le fichier
/// partiel retire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    pub max_bytes: u64,
    pub max_time: Duration,
}

/// Archives : release (`ciphera-<v>-<cible>.tar.gz`) et outils tiers.
pub const ARCHIVE_LIMIT: Limit = Limit {
    max_bytes: 512 * 1024 * 1024,
    max_time: Duration::from_secs(10 * 60),
};
/// Metadonnees : `SHA256SUMS` et sa signature minisign.
pub const METADATA_LIMIT: Limit = Limit {
    max_bytes: 1024 * 1024,
    max_time: Duration::from_secs(2 * 60),
};
/// Groupe du compte de service, a qui la cle des demandes est donnee en
/// lecture (`root:ciphera 0640`).
const SERVICE_GROUP: &str = "ciphera";

/// Nom d'unite systemd de Ciphera accepte dans une archive :
/// `ciphera[-<mot>]*.{service,socket,path,timer}`, minuscules, chiffres et
/// tirets, 64 caracteres au plus.
pub fn is_unit_name(name: &str) -> bool {
    let Some((stem, kind)) = name.rsplit_once('.') else {
        return false;
    };
    name.len() <= 64
        && matches!(kind, "service" | "socket" | "path" | "timer")
        && (stem == "ciphera" || stem.starts_with("ciphera-"))
        && !stem.ends_with('-')
        && !stem.contains("--")
        && stem
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// L'unite a-t-elle une section `[Install]` avec une cible (elle est alors
/// activee) ? `WantedBy=` : demarree aussi quand elle est nouvelle.
fn install_section(text: &str) -> (bool, bool) {
    let mut in_install = false;
    let (mut any, mut wanted) = (false, false);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_install = line == "[Install]";
            continue;
        }
        if !in_install {
            continue;
        }
        let key = line.split_once('=').map(|(k, _)| k.trim());
        match key {
            Some("WantedBy") => {
                any = true;
                wanted = true;
            }
            Some("RequiredBy" | "UpheldBy" | "Also") => any = true,
            _ => {}
        }
    }
    (any, wanted)
}

/// Registre des unites installees par Ciphera (`<share_dir>/units.list`,
/// une par ligne), ecrit par `install.sh` et par l'updater.
pub const UNITS_FILE: &str = "units.list";

/// Serveur distant : demande de mise a jour deposee par l'assistant root
/// (`ciphera-agent node-op`, meme nom que `nodeop::NODE_UPDATE_REQUEST`)
/// dans [`Paths::state_dir`] (root 0700) : une version `vX.Y.Z` et un saut
/// de ligne, lue puis retiree par l'updater ([`Mode::Request`]).
pub const NODE_REQUEST_FILE: &str = "node-request";
/// Taille maximale de cette demande.
const MAX_NODE_REQUEST_BYTES: u64 = 64;

/// Unites installees par Ciphera et presentes dans `unit_dir` : celles du
/// registre, ou celles de [`UNITS`] sans registre. Une autre unite
/// `ciphera-*` (ecrite par l'administrateur) n'est jamais touchee.
fn installed_units(paths: &Paths, role: Role) -> Vec<String> {
    let recorded: Vec<String> = match fs::read_to_string(paths.share_dir.join(UNITS_FILE)) {
        Ok(text) => text
            .lines()
            .map(str::trim)
            .filter(|u| is_unit_name(u))
            .map(str::to_string)
            .collect(),
        Err(_) => UNITS
            .iter()
            .filter(|u| role.installs_unit(u))
            .map(|u| u.to_string())
            .collect(),
    };
    let mut units: Vec<String> = recorded
        .into_iter()
        .filter(|u| {
            fs::symlink_metadata(paths.unit_dir.join(u)).is_ok_and(|m| m.file_type().is_file())
        })
        .collect();
    units.sort();
    units.dedup();
    units
}

/// Changement d'activation d'unites (`systemctl`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitChange {
    /// `systemctl disable` (`--now` si `stop`).
    pub disable: Vec<String>,
    pub stop: bool,
    /// `systemctl reenable` apres `daemon-reload` : unites nouvelles, ou
    /// unites retirees remises par un retour arriere (si elles etaient
    /// activees). Une unite conservee garde son etat.
    pub enable: Vec<String>,
    /// `systemctl start` ensuite (unites nouvelles `WantedBy=`).
    pub start: Vec<String>,
}

impl UnitChange {
    pub fn is_empty(&self) -> bool {
        self.disable.is_empty() && self.enable.is_empty() && self.start.is_empty()
    }
}

/// Unites changees par une mise a jour, notees au journal pour le retour
/// arriere.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct UnitJournal {
    /// Unites nouvelles activees : desactivees au retour arriere.
    added: Vec<String>,
    /// Unites retirees de la release : desactivees (fichiers gardes jusqu'au
    /// succes), reactivees au retour arriere.
    removed: Vec<String>,
    /// Unites retirees qui etaient activees : reactivees (et relancees) au
    /// retour arriere.
    previous_enabled: Vec<String>,
}
/// Sauvegardes de la base gardees dans `backup_dir`.
pub const KEEP_BACKUPS: usize = 5;
/// Extension des sauvegardes de la base.
const BACKUP_SUFFIX: &str = ".sql.zst";
/// Fiche d'une sauvegarde (`<ts>.meta.json`).
const META_SUFFIX: &str = ".meta.json";
/// Ligne de fin d'une sortie complete de `pg_dump`. Seuls la suivent des
/// lignes `--`, des lignes vides et, depuis pg_dump 17.6,
/// `\unrestrict <cle>` (voir [`dump_complete`]).
pub const DUMP_TRAILER: &str = "-- PostgreSQL database dump complete";
/// Fin de sortie examinee par [`dump_complete`].
const DUMP_TAIL_BYTES: usize = 1024;
/// Sauvegarde decompressee et verifiee, prete pour `psql` (state_dir).
const RESTORE_SQL: &str = "restore.sql";
/// Origine des releases (comme `install.sh`).
pub const DEFAULT_BASE_URL: &str = "https://get.ciphera.ch";
/// Origine des outils tiers (releases GitHub, comme `install.sh`).
pub const DEFAULT_TOOLS_BASE_URL: &str = "https://github.com";

const JOURNAL: &str = "journal.json";
const PREVIOUS: &str = "previous";
const STAGING: &str = "staging";
const VERSION_FILE: &str = "VERSION";
const NEW_SUFFIX: &str = ".ciphera-new";
const RESTORE_SUFFIX: &str = ".ciphera-restore";

/// Chemins de la machine.
#[derive(Clone, Debug)]
pub struct Paths {
    /// Racine de la machine (`/`) : outils de l'hote exiges par les unites.
    pub root: PathBuf,
    /// Binaires de Ciphera (`/usr/local/bin`).
    pub bin_dir: PathBuf,
    /// Outils du pipeline de build (`/usr/local/lib/ciphera/bin`).
    pub tools_dir: PathBuf,
    /// Images epinglees et version installee (`/usr/local/share/ciphera`).
    pub share_dir: PathBuf,
    /// Unites systemd (`/etc/systemd/system`).
    pub unit_dir: PathBuf,
    /// Dossiers des sockets (`/etc/tmpfiles.d/ciphera.conf`).
    pub tmpfiles: PathBuf,
    /// Configuration de l'instance (`/etc/ciphera`) : l'updater n'y lit
    /// que la cle des demandes (`update-hmac.key`) et `db_password`.
    pub config_dir: PathBuf,
    /// Demande du plan de controle (`/var/lib/ciphera/update-request.json`).
    pub request: PathBuf,
    /// Avancement d'une demande du panneau, a cote de la demande
    /// (`/var/lib/ciphera/update-status.json`, `root:ciphera 0640`).
    pub status: PathBuf,
    /// Etat de l'updater : journal, copies, telechargements
    /// (`/var/lib/ciphera-updater`, root, 0700).
    pub state_dir: PathBuf,
    /// Sauvegardes de la base (`/var/backups/ciphera`, root, 0700).
    pub backup_dir: PathBuf,
    /// Verrou (`/run/ciphera/update.lock`).
    pub lock: PathBuf,
    /// Configuration de l'updater (`/etc/ciphera-updater/updater.env`,
    /// root 0600).
    pub updater_config: PathBuf,
    /// Profils AppArmor (`/etc/apparmor.d`).
    pub apparmor_dir: PathBuf,
    /// Role de la machine (`/etc/ciphera-updater/role`, root 0644), pose
    /// par `install.sh --join` sur un serveur distant (`node`).
    pub role: PathBuf,
    /// Proprietaire attendu des fichiers de root lus par l'updater : 0 ;
    /// sous [`Paths::under`], l'utilisateur courant (tests sans root).
    pub root_uid: u32,
}

impl Paths {
    /// Chemins de production (ceux d'`install.sh`).
    pub fn system() -> Paths {
        Paths::with_root(Path::new("/"), 0)
    }

    /// Meme arborescence sous `root`, fichiers de root attendus a
    /// l'utilisateur courant : tests seulement (fonctionnalite `test-paths`,
    /// activee par les seuls tests du crate), jamais dans le binaire livre.
    #[cfg(any(test, feature = "test-paths"))]
    pub fn under(root: &Path) -> Paths {
        #[cfg(unix)]
        let uid = rustix::process::geteuid().as_raw();
        #[cfg(not(unix))]
        let uid = 0;
        Paths::with_root(root, uid)
    }

    fn with_root(root: &Path, root_uid: u32) -> Paths {
        Paths {
            root: root.to_path_buf(),
            bin_dir: root.join("usr/local/bin"),
            tools_dir: root.join("usr/local/lib/ciphera/bin"),
            share_dir: root.join("usr/local/share/ciphera"),
            unit_dir: root.join("etc/systemd/system"),
            tmpfiles: root.join("etc/tmpfiles.d/ciphera.conf"),
            config_dir: root.join("etc/ciphera"),
            request: root
                .join(shared::update::REQUEST_DIR.trim_start_matches('/'))
                .join(REQUEST_FILE),
            status: root
                .join(shared::update::REQUEST_DIR.trim_start_matches('/'))
                .join(STATUS_FILE),
            state_dir: root.join("var/lib/ciphera-updater"),
            backup_dir: root.join("var/backups/ciphera"),
            lock: root.join("run/ciphera/update.lock"),
            updater_config: root.join("etc/ciphera-updater/updater.env"),
            apparmor_dir: root.join("etc/apparmor.d"),
            role: root.join("etc/ciphera-updater/role"),
            root_uid,
        }
    }
}

/// Origine des releases et cle de verification.
#[derive(Clone, Debug)]
pub struct Sources {
    pub release_base_url: String,
    pub tools_base_url: String,
    /// Cles publiques minisign de confiance (base64, `RW…`) : une signature
    /// de l'une d'elles suffit (rotation, docs/security/release-signing.md).
    pub pubkeys: Vec<String>,
    /// Cible des archives (`x86_64-unknown-linux-musl`…).
    pub target: String,
}

/// Cles integrees (`install/ciphera.pub` : chaque ligne qui n'est ni vide
/// ni un commentaire minisign), les memes que celles du plan de controle
/// pour `latest.json`.
pub fn embedded_pubkeys() -> Vec<String> {
    shared::latest::embedded_pubkeys()
}

/// Cible des archives pour l'architecture de ce binaire.
pub fn host_target() -> Option<&'static str> {
    if cfg!(target_arch = "x86_64") {
        Some("x86_64-unknown-linux-musl")
    } else if cfg!(target_arch = "aarch64") {
        Some("aarch64-unknown-linux-musl")
    } else {
        None
    }
}

/// Mode test (`CIPHERA_INSTALL_TEST=1`) : lu seulement dans un build de
/// test (fonctionnalite `install-test`).
#[cfg(feature = "install-test")]
fn test_mode(get: &impl Fn(&str) -> Option<String>) -> bool {
    get("CIPHERA_INSTALL_TEST").as_deref() == Some("1")
}

/// Binaire livre : aucun mode test.
#[cfg(not(feature = "install-test"))]
fn test_mode(_: &impl Fn(&str) -> Option<String>) -> bool {
    false
}

/// Cle de test (`CIPHERA_TEST_MINISIGN_PUBKEY`), mode test exige.
#[cfg(feature = "install-test")]
fn test_pubkey(
    get: &impl Fn(&str) -> Option<String>,
    test: bool,
) -> Result<Option<String>, String> {
    match get("CIPHERA_TEST_MINISIGN_PUBKEY").filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(_) if !test => Err("CIPHERA_TEST_MINISIGN_PUBKEY est reservee aux tests \
                                 (CIPHERA_INSTALL_TEST=1) : refusee"
            .into()),
        Some(k)
            if k.starts_with("RW")
                && k.len() == 56
                && k.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)) =>
        {
            Ok(Some(k))
        }
        Some(_) => Err("CIPHERA_TEST_MINISIGN_PUBKEY invalide".into()),
    }
}

/// Binaire livre : seulement les cles integrees.
#[cfg(not(feature = "install-test"))]
fn test_pubkey(_: &impl Fn(&str) -> Option<String>, _: bool) -> Result<Option<String>, String> {
    Ok(None)
}

impl Sources {
    /// Origines et cle par defaut. Surcharges de test (memes variables
    /// qu'`install.sh`) : origines refusees hors mode test ; mode test et
    /// cle de test lus seulement dans un build de test (fonctionnalite
    /// `install-test`), jamais dans le binaire livre.
    pub fn from_env(get: impl Fn(&str) -> Option<String>, target: &str) -> Result<Sources, String> {
        let test = test_mode(&get);
        let url = |name: &str, default: &str| -> Result<String, String> {
            match get(name).filter(|v| !v.is_empty() && v != default) {
                None => Ok(default.to_string()),
                Some(_) if !test => Err(format!("{name} est reservee aux tests : refusee")),
                Some(v) if !v.starts_with("https://") => {
                    Err(format!("{name} doit commencer par https://"))
                }
                Some(v) if !v.bytes().all(release::url_byte) => {
                    Err(format!("{name} contient des caracteres interdits"))
                }
                Some(v) => Ok(v.trim_end_matches('/').to_string()),
            }
        };
        let pubkeys = match test_pubkey(&get, test)? {
            Some(k) => vec![k],
            None => embedded_pubkeys(),
        };
        Ok(Sources {
            release_base_url: url("CIPHERA_RELEASE_BASE_URL", DEFAULT_BASE_URL)?,
            tools_base_url: url("CIPHERA_TOOLS_BASE_URL", DEFAULT_TOOLS_BASE_URL)?,
            pubkeys,
            target: target.to_string(),
        })
    }
}

/// Appels au systeme, remplaces par un systeme simule dans les tests.
pub trait System: Sync {
    /// Telecharge `url` (https) dans `dest`, sans jamais ecrire plus de
    /// `limit.max_bytes` octets ni depasser `limit.max_time` : au-dela,
    /// echec (le fichier partiel peut rester, l'appelant le retire).
    fn download(&self, url: &str, dest: &Path, limit: Limit) -> io::Result<()>;
    /// Sauvegarde de la base (sortie de `pg_dump` compressee zstd) dans `dest`.
    fn pg_dump(&self, dest: &Path) -> io::Result<()>;
    /// Derniere migration appliquee (`_sqlx_migrations`).
    fn latest_migration(&self) -> io::Result<u32>;
    /// Remplace la base (schema et donnees) par `sql`, sortie de `pg_dump`
    /// deja decompressee et verifiee (fin presente), le plan de controle
    /// arrete ; une seule transaction.
    fn restore_db(&self, sql: &Path) -> io::Result<()>;
    /// Arrete le plan de controle (avant une restauration de la base).
    fn stop_services(&self) -> io::Result<()>;
    /// Relit les unites et redemarre les services de Ciphera.
    fn restart_services(&self) -> io::Result<()>;
    /// Serveur distant : relit les unites et relance l'agent et le proxy
    /// s'ils tournaient ; jamais `ciphera.service`.
    fn restart_node_services(&self) -> io::Result<()>;
    /// `GET /api/health` repond-il 200 (panneau servi, base jointe) avant
    /// `timeout` ?
    fn wait_healthy(&self, timeout: Duration) -> bool;
    /// Services de [`SERVICES`] actifs avant la mise a jour, avec leur
    /// invocation systemd (`InvocationID`).
    fn running_services(&self) -> io::Result<Vec<(String, String)>>;
    /// Chaque service de `before` tourne de nouveau (nouvelle invocation :
    /// nouveaux binaires) et reste actif, sans redemarrage automatique,
    /// pendant `window`. Sinon, la raison.
    fn services_settled(&self, before: &[(String, String)], window: Duration)
    -> Result<(), String>;
    /// Unites de `units` activees (`systemctl is-enabled` : `enabled`).
    fn enabled_units(&self, units: &[String]) -> io::Result<Vec<String>>;
    /// Desactive, relit (`daemon-reload`), puis active et demarre des unites.
    fn apply_units(&self, change: &UnitChange) -> io::Result<()>;
    /// Etape de post-installation du nouveau `ciphera-cli` (`post-install
    /// --from <ancienne> --to <nouvelle>`), fichiers en place, avant le
    /// redemarrage : ce que la nouvelle version doit ajuster sur la machine.
    /// Un echec ramene la version precedente.
    fn post_install(&self, from: Version, to: Version) -> io::Result<()>;
    /// Version majeure d'`apparmor_parser` (`--version`) ; `None` si
    /// illisible.
    fn apparmor_parser_major(&self) -> Option<u32>;
    /// Secondes depuis l'epoque Unix.
    fn now(&self) -> u64;
}

/// Version majeure dans la sortie de `apparmor_parser --version`
/// (`AppArmor parser version 4.0.1`).
pub fn parse_apparmor_parser_major(text: &str) -> Option<u32> {
    let version = text
        .lines()
        .next()?
        .trim()
        .strip_prefix("AppArmor parser version ")?;
    version.split('.').next()?.parse().ok()
}

/// Variante du profil de buildkitd pour un `apparmor_parser` de version
/// majeure `major`, comme `install.sh` : AppArmor 4 a partir de 4, AppArmor 3
/// sinon (version illisible comprise : l'ABI 3.0 est aussi lue par les
/// parsers 4).
pub fn apparmor_variant(major: Option<u32>) -> &'static str {
    match major {
        Some(m) if m >= 4 => APPARMOR_PROFILE,
        _ => APPARMOR_PROFILE_ABI3,
    }
}

/// Origine de la version a installer.
#[derive(Clone, Debug)]
pub enum Mode {
    /// Demande deposee par le plan de controle (ou reprise seule si aucune).
    Request,
    /// Ligne de commande (root) : `--version`, avec `--allow-downgrade`
    /// pour accepter une version inferieure ou egale, qui exige
    /// `--restore-db` (sauvegarde de la base prise sous cette version).
    Manual {
        version: Version,
        allow_downgrade: bool,
        restore_db: Option<PathBuf>,
    },
    /// Ligne de commande (root) : `--latest`, derniere version publiee lue
    /// dans `releases/latest.json`, signe minisign et verifie avant tout
    /// usage (`shared::latest`) ; ensuite comme `--version` (jamais de
    /// retour en arriere).
    Latest,
    /// Demarrage de la machine (`ciphera-updater-recover.service`, avant
    /// les services) : reprise d'une mise a jour interrompue seulement, sans
    /// arreter ni relancer de service.
    Recover,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Aucune demande, rien a reprendre.
    NoRequest,
    /// Mise a jour interrompue annulee (aucune demande ensuite).
    Recovered,
    /// Reprise (`--recover`) sans effet : le verrou est tenu par un updater
    /// en cours, qui a la charge du journal (voir [`run`]).
    Busy,
    Updated {
        from: Version,
        to: Version,
    },
}

#[derive(Debug)]
pub enum UpdateError {
    /// Demande invalide (HMAC, date, format) : ignoree, rien n'est fait.
    Ignored(String),
    /// Version refusee (inferieure ou egale a l'installee).
    Refused(String),
    /// Telechargement ou verification en echec : rien n'a change.
    Verification(String),
    /// Sauvegarde de la base impossible : rien n'a change.
    Backup(String),
    /// Nouvelle version installee puis retiree (healthcheck en echec).
    RolledBack(String),
    /// Erreur locale (fichiers, verrou).
    Io(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ignored(m) => write!(f, "demande ignoree : {m}"),
            Self::Refused(m) => write!(f, "mise a jour refusee : {m}"),
            Self::Verification(m) => write!(f, "verification en echec, rien n'est modifie : {m}"),
            Self::Backup(m) => write!(
                f,
                "sauvegarde de la base impossible, rien n'est modifie : {m}"
            ),
            Self::RolledBack(m) => write!(f, "retour a la version precedente : {m}"),
            Self::Io(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for UpdateError {}

fn io_err(what: &str) -> impl Fn(io::Error) -> UpdateError + '_ {
    move |e| UpdateError::Io(format!("{what} : {e}"))
}

/// Avancement d'une demande du panneau, ecrit dans `update-status.json`
/// ([`Paths::status`], `root:ciphera 0640`, voir
/// [`shared::update::status`]) : chaque etape, puis l'issue. Seulement pour
/// une demande du panneau ([`Mode::Request`]) ; une ecriture en echec
/// n'arrete jamais la mise a jour. La cause ecrite est un texte court et
/// fixe par type d'echec : jamais le message complet (chemins).
struct Progress<'a> {
    sys: &'a dyn System,
    paths: &'a Paths,
    on: bool,
    /// Version visee et version de depart.
    target: Cell<Option<(Version, Version)>>,
    /// Date de la demande (`requested_at` signe), recopiee dans
    /// l'avancement pour le rapprochement par le plan de controle.
    requested_at: Cell<u64>,
    /// Derniere etape ecrite.
    reached: Cell<Option<UpdateState>>,
    /// Un retour arriere a echoue (voir [`rollback`]) : l'issue est
    /// `failed`, quelle que soit l'erreur rendue.
    rollback_failed: Cell<bool>,
}

/// Issue de la reprise d'une execution interrompue.
#[derive(Clone, Copy)]
enum Recovery {
    /// Aucun journal : rien n'avait ete modifie.
    Nothing,
    /// Journal rejoue : version precedente remise en place.
    RolledBack,
    /// Journal present, restauration en echec : intervention necessaire.
    Failed,
}

impl<'a> Progress<'a> {
    fn new(sys: &'a dyn System, paths: &'a Paths, on: bool) -> Self {
        Progress {
            sys,
            paths,
            on,
            target: Cell::new(None),
            requested_at: Cell::new(0),
            reached: Cell::new(None),
            rollback_failed: Cell::new(false),
        }
    }

    fn begin(&self, to: Version, from: Version) {
        self.target.set(Some((to, from)));
    }

    fn step(&self, state: UpdateState) {
        self.reached.set(Some(state));
        self.write(state, "");
    }

    fn write(&self, state: UpdateState, detail: &str) {
        if !self.on {
            return;
        }
        let Some((to, from)) = self.target.get() else {
            return;
        };
        self.publish(&UpdateStatus::new(
            to,
            from,
            self.requested_at.get(),
            state,
            self.sys.now(),
            detail,
        ));
    }

    fn publish(&self, status: &UpdateStatus) {
        let group = group_id(self.paths, SERVICE_GROUP);
        if let Err(e) = write_status(&self.paths.status, status, group) {
            eprintln!("attention : avancement pour le panneau non ecrit : {e}");
        }
    }

    /// Avancement laisse non final par une execution interrompue (arret
    /// brutal) : `rolled_back` si un journal a ete rejoue, `failed` si sa
    /// restauration a echoue ; sans journal, `done` si la version visee est
    /// installee (arret apres le retrait du journal, avant l'issue), sinon
    /// `refused` (rien n'avait ete modifie). Quel que soit le mode.
    fn interrupted(&self, recovery: Recovery) {
        let Some(old) = read_status(&self.paths.status) else {
            return;
        };
        if old.state.is_final() {
            return;
        }
        let (Ok(to), Ok(from)) = (old.version.parse(), old.from.parse()) else {
            return;
        };
        let (state, detail) = match recovery {
            Recovery::RolledBack => (
                UpdateState::RolledBack,
                "Mise à jour interrompue (arrêt brutal) : version précédente remise en place.",
            ),
            Recovery::Failed => (UpdateState::Failed, ROLLBACK_FAILED),
            Recovery::Nothing if installed(self.paths) == to => (UpdateState::Done, ""),
            Recovery::Nothing => (
                UpdateState::Refused,
                "Mise à jour interrompue avant toute modification.",
            ),
        };
        self.publish(&UpdateStatus::new(
            to,
            from,
            old.requested_at,
            state,
            self.sys.now(),
            detail,
        ));
    }

    fn finish(&self, result: &Result<Outcome, UpdateError>) {
        let (state, detail) = match result {
            Ok(Outcome::Updated { .. }) => (UpdateState::Done, ""),
            Ok(_) => return,
            Err(e) => self.failure(e),
        };
        self.write(state, detail);
    }

    fn failure(&self, e: &UpdateError) -> (UpdateState, &'static str) {
        if self.rollback_failed.get() {
            return (UpdateState::Failed, ROLLBACK_FAILED);
        }
        let reached = self.reached.get();
        let modified = matches!(
            reached,
            Some(UpdateState::Installing | UpdateState::Restarting | UpdateState::Stabilizing)
        );
        let refused = UpdateState::Refused;
        let rolled_back = UpdateState::RolledBack;
        match e {
            UpdateError::Ignored(_) => (
                refused,
                "Demande refusée par l'updater (signature ou date invalide) : rien n'a été modifié.",
            ),
            UpdateError::Refused(_) if reached == Some(UpdateState::Verifying) => (
                refused,
                "Outil requis absent de la machine (voir journalctl -u ciphera-updater.service) : \
                 rien n'a été modifié.",
            ),
            UpdateError::Refused(_) => (
                refused,
                "Version refusée (pas plus récente que la version installée) : rien n'a été modifié.",
            ),
            UpdateError::Verification(_) => (
                refused,
                "Release invalide (téléchargement, signature ou empreinte) : rien n'a été modifié.",
            ),
            UpdateError::Backup(_) => (
                refused,
                "Sauvegarde de la base impossible : rien n'a été modifié.",
            ),
            UpdateError::RolledBack(_) => match reached {
                Some(UpdateState::Stabilizing) => (
                    rolled_back,
                    "Services instables après le redémarrage : version précédente remise en \
                     place, base restaurée.",
                ),
                Some(UpdateState::Restarting) => (
                    rolled_back,
                    "Le panneau ne répondait pas après le redémarrage : version précédente \
                     remise en place, base restaurée.",
                ),
                _ => (
                    rolled_back,
                    "Échec de l'installation : version précédente remise en place.",
                ),
            },
            UpdateError::Io(_) if modified => (
                rolled_back,
                "Erreur pendant l'installation : voir journalctl -u ciphera-updater.service.",
            ),
            UpdateError::Io(_) => (
                refused,
                "Erreur locale avant l'installation (voir journalctl -u \
                 ciphera-updater.service) : rien n'a été modifié.",
            ),
        }
    }
}

/// Cause ecrite quand le retour arriere n'a pas abouti.
const ROLLBACK_FAILED: &str = "Retour arrière incomplet : intervention nécessaire (voir journalctl -u ciphera-updater.service).";

/// Retour a la version precedente ([`restore`]) ; en echec, l'issue de la
/// demande devient `failed` (intervention necessaire).
fn rollback(
    sys: &dyn System,
    paths: &Paths,
    role: Role,
    live: bool,
    progress: &Progress,
) -> Result<(), UpdateError> {
    restore(sys, paths, role, live).inspect_err(|_| progress.rollback_failed.set(true))
}

/// Applique une mise a jour (voir la documentation du module). Une demande
/// du panneau ecrit son avancement ([`Progress`]).
pub fn run(
    mode: Mode,
    sys: &dyn System,
    paths: &Paths,
    sources: &Sources,
) -> Result<Outcome, UpdateError> {
    // Avant tout le reste (verrou, demande, telechargement).
    let role = read_role(paths)?;
    // Avancement pour le panneau : plan de controle seulement (un noeud n'a
    // ni panneau ni /var/lib/ciphera).
    let progress = Progress::new(
        sys,
        paths,
        role == Role::Control && matches!(mode, Mode::Request),
    );
    let result = run_with(mode, role, sys, paths, sources, &progress);
    progress.finish(&result);
    result
}

/// Role de la machine ([`Role`]) : marqueur absent, plan de controle ;
/// marqueur lu comme `install.sh` le lit (fichier ordinaire jamais suivi
/// s'il est un lien, de root, premiere ligne `node`), serveur distant. Un
/// marqueur present sous une autre forme est refuse.
fn read_role(paths: &Paths) -> Result<Role, UpdateError> {
    let meta = match fs::symlink_metadata(&paths.role) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Role::Control),
        Err(e) => {
            return Err(UpdateError::Refused(format!(
                "role de la machine illisible ({}) : {e}",
                paths.role.display()
            )));
        }
    };
    #[cfg(unix)]
    let owned_by_root = {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == paths.root_uid
    };
    #[cfg(not(unix))]
    let owned_by_root = true;
    let first_line = if meta.file_type().is_file() && owned_by_root {
        fs::read_to_string(&paths.role)
            .ok()
            .and_then(|t| t.lines().next().map(str::to_owned))
    } else {
        None
    };
    if first_line.as_deref() == Some("node") {
        return Ok(Role::Node);
    }
    Err(UpdateError::Refused(format!(
        "role de la machine inattendu ({}) : fichier de root contenant node attendu, \
         a corriger ou a retirer",
        paths.role.display()
    )))
}

fn run_with(
    mode: Mode,
    role: Role,
    sys: &dyn System,
    paths: &Paths,
    sources: &Sources,
    progress: &Progress,
) -> Result<Outcome, UpdateError> {
    // Serveur distant : aucune base, donc aucun retour arriere de version
    // (il exige une sauvegarde de la base de la version visee).
    if role == Role::Node
        && matches!(
            &mode,
            Mode::Manual {
                allow_downgrade: true,
                ..
            } | Mode::Manual {
                restore_db: Some(_),
                ..
            }
        )
    {
        return Err(UpdateError::Refused(
            "serveur distant : retour a une version anterieure non pris en charge (aucune \
             base sur un noeud) ; installer la version voulue avec install.sh apres \
             uninstall.sh"
                .into(),
        ));
    }
    // 1. Version demandee.
    let live = !matches!(mode, Mode::Recover);
    let (target, allow_downgrade, restore_db) = match mode {
        Mode::Manual {
            version,
            allow_downgrade,
            restore_db,
        } => {
            // Cle des demandes creee si elle manque (le panneau en a besoin
            // pour les prochaines) ; inutile a cette mise a jour. Pas de
            // panneau sur un serveur distant.
            if role == Role::Control
                && let Err(e) = request_key(paths)
            {
                eprintln!("attention : {e}");
            }
            (Some(version), allow_downgrade, restore_db)
        }
        Mode::Latest => {
            if role == Role::Control
                && let Err(e) = request_key(paths)
            {
                eprintln!("attention : {e}");
            }
            let dir = paths
                .state_dir
                .join(format!("latest-{}", std::process::id()));
            reset_dir(&dir)?;
            let latest = release::fetch_latest(sys, &dir, sources).map_err(|e| match e {
                release::LatestFetch::Download(m) => UpdateError::Io(m),
                release::LatestFetch::Invalid(m) => UpdateError::Verification(m),
            });
            let _ = fs::remove_dir_all(&dir);
            (Some(latest?), false, None)
        }
        // Serveur distant : aucune demande du panneau (pas de
        // /var/lib/ciphera) ; la mise a jour arrive par l'assistant root
        // ([`NODE_REQUEST_FILE`]). Sans elle, reprise seule.
        Mode::Request if role == Role::Node => (read_node_request(paths)?, false, None),
        Mode::Request => (read_request(sys, paths, progress)?, false, None),
        Mode::Recover => (None, false, None),
    };
    let given = match (allow_downgrade, target) {
        (true, Some(to)) => Some(check_downgrade_dump(paths, restore_db.as_deref(), to)?),
        _ if restore_db.is_some() => {
            return Err(UpdateError::Refused(
                "--restore-db n'est accepte qu'avec --allow-downgrade".into(),
            ));
        }
        _ => None,
    };
    if let Some(to) = target {
        progress.begin(to, installed(paths));
        check_newer(installed(paths), to, allow_downgrade)?;
    }

    // 2. Verrou (relache a la fin du processus, meme en cas de panique).
    // La reprise ne l'attend jamais : `ciphera-updater-recover.service` est
    // tire par chaque demarrage des services (`RequiredBy=`), y compris le
    // `systemctl restart` de l'updater en cours, qui tient le verrou et
    // attend ce demarrage. Verrou tenu = un updater vivant a la charge du
    // journal : la reprise s'arrete aussitot, avec succes.
    let Some(_lock) = lock(paths, live)? else {
        eprintln!("mise a jour en cours (verrou tenu) : reprise laissee a l'updater actif");
        return Ok(Outcome::Busy);
    };

    // 3. Reprise d'une mise a jour interrompue. Au demarrage (Recover), les
    // services ne tournent pas encore : ni arret ni redemarrage.
    // Sauvegarde decompressee laissee par une execution interrompue
    // (arret brutal pendant une restauration) : effacee.
    scrub_restore_sql(&paths.state_dir.join(RESTORE_SQL));
    let mut recovered = false;
    if paths.state_dir.join(JOURNAL).exists() {
        eprintln!("mise a jour interrompue detectee : retour a la version precedente");
        if let Err(e) = rollback(sys, paths, role, live, progress) {
            progress.interrupted(Recovery::Failed);
            return Err(e);
        }
        recovered = true;
    }
    progress.interrupted(if recovered {
        Recovery::RolledBack
    } else {
        Recovery::Nothing
    });
    let Some(to) = target else {
        return Ok(if recovered {
            Outcome::Recovered
        } else {
            Outcome::NoRequest
        });
    };
    let from = installed(paths);
    progress.begin(to, from);
    check_newer(from, to, allow_downgrade)?;
    progress.step(UpdateState::Requested);

    // 4. Telechargement et verification, sans rien modifier.
    let staging = paths.state_dir.join(STAGING);
    reset_dir(&staging)?;
    progress.step(UpdateState::Downloading);
    // Unites du role seulement : jamais `ciphera.service` ni le signataire
    // sur un noeud, jamais l'assistant du noeud sur le plan de controle.
    let staged = release::fetch(sys, &staging, sources, to, role)
        .map(|mut s| {
            s.units.retain(|u| role.installs_unit(u));
            s
        })
        .map_err(UpdateError::Verification);
    let result = staged.and_then(|staged| {
        install(
            sys,
            paths,
            role,
            &staging,
            &staged,
            (from, to),
            given.as_ref(),
            progress,
        )
    });
    let _ = fs::remove_dir_all(&staging);
    result
}

/// Fiche d'une sauvegarde : version de Ciphera et derniere migration
/// appliquee au moment du `pg_dump`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupMeta {
    pub version: String,
    pub migration: u32,
}

/// Sauvegarde donnee a `--restore-db`, verifiee.
struct GivenDump {
    path: PathBuf,
    meta: BackupMeta,
}

fn meta_path(dump: &Path) -> Option<PathBuf> {
    let name = dump.file_name()?.to_str()?;
    let stem = name.strip_suffix(BACKUP_SUFFIX)?;
    Some(dump.with_file_name(format!("{stem}{META_SUFFIX}")))
}

/// `--allow-downgrade` exige une sauvegarde de la base prise sous la
/// version visee : dans `backup_dir` (root 0700), fichier ordinaire (pas de
/// lien), fiche presente et de cette version, contenu complet.
fn check_downgrade_dump(
    paths: &Paths,
    dump: Option<&Path>,
    to: Version,
) -> Result<GivenDump, UpdateError> {
    let refused = |m: String| Err(UpdateError::Refused(m));
    let Some(dump) = dump else {
        return refused(
            "--allow-downgrade exige --restore-db <sauvegarde.sql.zst> : une version \
             anterieure ne demarre pas sur la base migree par la version installee. \
             Donner une sauvegarde prise sous la version visee (/var/backups/ciphera) ; \
             ce qui a ete ecrit depuis cette sauvegarde sera perdu"
                .into(),
        );
    };
    match fs::symlink_metadata(dump) {
        Ok(m) if m.is_file() => {}
        Ok(_) => {
            return refused(format!(
                "sauvegarde {} : fichier ordinaire attendu (lien refuse)",
                dump.display()
            ));
        }
        Err(_) => return refused(format!("sauvegarde {} introuvable", dump.display())),
    }
    // Chemin resolu, garde jusqu'a la restauration : un dossier lien sur le
    // chemin donne ne peut plus etre redirige entre la verification et
    // l'usage (`backup_dir` et ses parents sont a root).
    let given = dump;
    let Ok(dump) = fs::canonicalize(given) else {
        return refused(format!("sauvegarde {} introuvable", given.display()));
    };
    let dump = dump.as_path();
    let inside = match (dump.parent(), fs::canonicalize(&paths.backup_dir)) {
        (Some(dir), Ok(backups)) => dir == backups,
        _ => false,
    };
    let named = dump
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(BACKUP_SUFFIX) && !n.starts_with('.'));
    if !inside || !named {
        return refused(format!(
            "sauvegarde {} refusee : seules les sauvegardes <date>.sql.zst de \
             /var/backups/ciphera (root 0700) sont utilisables",
            dump.display()
        ));
    }
    let Some(meta) = meta_path(dump).and_then(|m| read_meta(&m).ok()) else {
        return refused(format!(
            "fiche de la sauvegarde {} absente ou illisible (<date>.meta.json) : \
                 version et migrations inconnues",
            dump.display()
        ));
    };
    if meta.version != to.to_string() {
        return refused(format!(
            "sauvegarde prise sous {}, pas sous {to} : un binaire plus ancien migrerait \
             cette base, ce qui a ete ecrit depuis serait perdu sans le dire",
            meta.version
        ));
    }
    if let Err(e) = decode_dump(dump, &mut io::sink()) {
        return refused(format!("sauvegarde {} invalide : {e}", dump.display()));
    }
    Ok(GivenDump {
        path: dump.to_path_buf(),
        meta,
    })
}

fn read_meta(path: &Path) -> io::Result<BackupMeta> {
    let mut file = open_nofollow(path)?;
    let mut buf = Vec::new();
    (&mut file).take(4096).read_to_end(&mut buf)?;
    serde_json::from_slice(&buf).map_err(io::Error::other)
}

/// Ouvre un fichier ordinaire sans suivre de lien ni bloquer.
fn open_nofollow(path: &Path) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        opts.custom_flags(flags.bits() as i32);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("pas un fichier ordinaire"));
    }
    Ok(file)
}

/// Decompresse entierement la sauvegarde `dump` vers `out` et verifie la
/// fin de `pg_dump` : une sauvegarde coupee, abimee ou interrompue echoue.
fn decode_dump(dump: &Path, out: &mut dyn Write) -> io::Result<()> {
    struct Tail<'a> {
        out: &'a mut dyn Write,
        tail: Vec<u8>,
    }
    impl Write for Tail<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = self.out.write(buf)?;
            self.tail.extend_from_slice(&buf[..n]);
            let keep = DUMP_TAIL_BYTES;
            if self.tail.len() > 4 * keep {
                self.tail.drain(..self.tail.len() - keep);
            }
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.out.flush()
        }
    }
    let file = open_nofollow(dump)?;
    let mut tail = Tail {
        out,
        tail: Vec::new(),
    };
    zstd::stream::copy_decode(file, &mut tail)?;
    tail.flush()?;
    if !dump_complete(&String::from_utf8_lossy(&tail.tail)) {
        return Err(io::Error::other(
            "fin de pg_dump absente (sauvegarde incomplete)",
        ));
    }
    Ok(())
}

/// Verifie une sauvegarde `<ts>.sql.zst` sans l'ecrire nulle part :
/// decompression complete et fin de `pg_dump` (voir [`dump_complete`]).
pub fn verify_dump(dump: &Path) -> io::Result<()> {
    decode_dump(dump, &mut io::sink())
}

/// Fin d'une sortie complete de `pg_dump` (format texte) : en partant de la
/// fin, seules des lignes vides, `--` et `\unrestrict <cle>` (pg_dump 17.6
/// et suivants) precedent la ligne [`DUMP_TRAILER`].
pub fn dump_complete(tail: &str) -> bool {
    for line in tail.lines().rev() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line == "--" || line.starts_with("\\unrestrict ") {
            continue;
        }
        return line == DUMP_TRAILER;
    }
    false
}

/// Sauvegarde decompressee et verifiee (`<state_dir>/restore.sql`, root
/// 0600), en clair : a la destruction de cette garde, quelle que soit
/// l'issue de la restauration (reussie, en echec, retour arriere
/// incomplet), le fichier est reecrit a zero puis retire, et son chemin
/// journalise ([`scrub_restore_sql`]).
struct RestoreSql(PathBuf);

impl RestoreSql {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for RestoreSql {
    fn drop(&mut self) {
        scrub_restore_sql(&self.0);
    }
}

/// Reecrit `sql` a zero (donnees sur disque), puis le retire ; journalise
/// son chemin. Ouvert sans suivre de lien : un lien symbolique, ou un
/// fichier a plusieurs noms (lien dur vers un autre fichier), est
/// seulement retire, jamais reecrit. Absent : rien.
fn scrub_restore_sql(sql: &Path) {
    let meta = match fs::symlink_metadata(sql) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            eprintln!(
                "attention : sauvegarde decompressee {} : {e}",
                sql.display()
            );
            return;
        }
    };
    if meta.is_file()
        && let Err(e) = zero_file(sql)
    {
        eprintln!(
            "attention : sauvegarde decompressee {} non reecrite a zero : {e}",
            sql.display()
        );
    }
    match fs::remove_file(sql) {
        Ok(()) => eprintln!("sauvegarde decompressee effacee : {}", sql.display()),
        Err(e) => eprintln!(
            "attention : sauvegarde decompressee {} non retiree : {e}",
            sql.display()
        ),
    }
}

/// Remplace tout le contenu de `path` par des zeros, sur place ; refuse un
/// fichier qui a d'autres noms (il n'est pas a nous).
fn zero_file(path: &Path) -> io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        opts.custom_flags(flags.bits() as i32);
    }
    let mut file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("pas un fichier ordinaire"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            return Err(io::Error::other("lien dur vers un autre fichier"));
        }
    }
    let zeros = vec![0u8; 64 * 1024];
    let mut left = meta.len();
    while left > 0 {
        let n = left.min(zeros.len() as u64) as usize;
        file.write_all(&zeros[..n])?;
        left -= n as u64;
    }
    file.sync_all()
}

/// Verifie `dump` en le decompressant dans `<state_dir>/restore.sql` (root
/// 0600), puis le rejoue ; rien n'est touche si la verification echoue.
fn prepare_restore(paths: &Paths, dump: &Path) -> Result<RestoreSql, UpdateError> {
    let path = paths.state_dir.join(RESTORE_SQL);
    scrub_restore_sql(&path);
    let invalid = |e: io::Error| {
        UpdateError::Io(format!(
            "sauvegarde {} invalide, base non restauree : {e}",
            dump.display()
        ))
    };
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let mut file = opts.open(&path).map_err(invalid)?;
    // Garde des la creation : un fichier partiel est efface aussi.
    let sql = RestoreSql(path);
    let written = decode_dump(dump, &mut file).and_then(|()| file.sync_all());
    drop(file);
    written.map_err(invalid)?;
    Ok(sql)
}

#[allow(clippy::too_many_arguments)]
fn install(
    sys: &dyn System,
    paths: &Paths,
    role: Role,
    staging: &Path,
    staged: &release::Staged,
    (from, to): (Version, Version),
    given: Option<&GivenDump>,
    progress: &Progress,
) -> Result<Outcome, UpdateError> {
    // Retour arriere : la sauvegarde donnee porte les migrations de la
    // release visee.
    if let Some(g) = given
        && g.meta.migration != staged.migration
    {
        return Err(UpdateError::Refused(format!(
            "sauvegarde {} : derniere migration {} au lieu de {} pour {to}",
            g.path.display(),
            g.meta.migration,
            staged.migration
        )));
    }

    // Outils de l'hote appeles par les nouvelles unites (`nft` pour le
    // filtrage des builds) : absents, l'unite ne demarrerait pas. Refus
    // avant toute modification.
    progress.step(UpdateState::Verifying);
    check_host_tools(paths, staged)?;
    // Services en marche avant la mise a jour : ils doivent tourner de
    // nouveau, sur les nouveaux binaires, et rester stables.
    let running = sys
        .running_services()
        .map_err(io_err("etat des services"))?;

    // 5. Sauvegarde de la base, puis anciennes sauvegardes retirees. Aucune
    // base sur un serveur distant.
    progress.step(UpdateState::BackingUp);
    let dump = match role {
        Role::Control => {
            let dump = backup(sys, paths, from)?;
            let mut keep = vec![dump.as_path()];
            keep.extend(given.map(|g| g.path.as_path()));
            prune_backups(paths, &keep);
            Some(dump)
        }
        Role::Node => None,
    };

    // 6. Remplacement (journal d'abord), puis unites activees ou
    // desactivees selon l'archive, puis etape du nouveau binaire.
    let version_file = staging.join(VERSION_FILE);
    fs::write(&version_file, format!("{to}\n")).map_err(io_err("version"))?;
    let units_file = staging.join(UNITS_FILE);
    let listed: String = staged.units.iter().map(|u| format!("{u}\n")).collect();
    fs::write(&units_file, listed).map_err(io_err("registre des unites"))?;
    let (units, change) = unit_changes(sys, paths, role, staged)?;
    let apparmor = apparmor_source(sys, paths, staged);
    let plan = plan(paths, role, staged, apparmor, &version_file, &units_file);
    progress.step(UpdateState::Installing);
    if let Err(e) = replace(paths, &plan, from, to, dump.as_deref(), &units) {
        if paths.state_dir.join(JOURNAL).exists()
            && let Err(r) = rollback(sys, paths, role, true, progress)
        {
            eprintln!("retour arriere en echec : {r}");
        }
        return Err(e);
    }
    let prepared = if change.is_empty() {
        Ok(())
    } else {
        sys.apply_units(&change)
            .map_err(|e| format!("activation des unites : {e}"))
    }
    .and_then(|()| {
        sys.post_install(from, to)
            .map_err(|e| format!("post-installation de {to} : {e}"))
    });
    if let Err(e) = prepared {
        rollback(sys, paths, role, true, progress)?;
        return Err(UpdateError::RolledBack(format!(
            "{e} ; {from} remise en place"
        )));
    }

    // Serveur distant : ni base ni panneau ; succes quand l'agent et le
    // proxy relances sur les nouveaux binaires restent stables.
    if role == Role::Node {
        let verdict = sys
            .restart_node_services()
            .map_err(|e| format!("redemarrage des services en echec : {e}"))
            .and_then(|()| sys.services_settled(&running, SETTLE_WINDOW));
        if let Err(why) = verdict {
            rollback(sys, paths, role, true, progress)?;
            return Err(UpdateError::RolledBack(format!(
                "{to} installee mais {why} : {from} remise en place"
            )));
        }
        return Ok(finish_install(sys, paths, &units, from, to));
    }

    // 7. Base de la version visee (retour arriere), puis redemarrage et
    // healthcheck (le journal note `started` avant les renommages).
    if let Some(g) = given {
        // `sql` est efface a la fin de la fermeture, quelle que soit l'issue.
        let restored = prepare_restore(paths, &g.path).and_then(|sql| {
            sys.stop_services()
                .and_then(|()| sys.restore_db(sql.path()))
                .map_err(|e| UpdateError::Io(format!("restauration de {} : {e}", g.path.display())))
        });
        if let Err(e) = restored {
            rollback(sys, paths, role, true, progress)?;
            return Err(UpdateError::RolledBack(format!(
                "{e} ; {from} remise en place"
            )));
        }
    }
    let dump = dump.unwrap_or_default();
    // Succes : panneau servi et base jointe, puis chaque service qui
    // tournait avant relance sur les nouveaux binaires et stable.
    let s = HEALTH_TIMEOUT.as_secs();
    progress.step(UpdateState::Restarting);
    let verdict = match sys.restart_services() {
        Ok(()) if sys.wait_healthy(HEALTH_TIMEOUT) => {
            progress.step(UpdateState::Stabilizing);
            sys.services_settled(&running, SETTLE_WINDOW)
        }
        Ok(()) => Err(format!(
            "/api/health ne repond pas (ou sans la base) en {s} s"
        )),
        Err(e) => Err(format!("redemarrage des services en echec : {e}")),
    };
    if let Err(why) = verdict {
        rollback(sys, paths, role, true, progress)?;
        if !sys.wait_healthy(HEALTH_TIMEOUT) {
            eprintln!("attention : le panneau ne repond pas non plus apres le retour arriere");
        }
        return Err(UpdateError::RolledBack(format!(
            "{to} installee mais {why} : {from} remise en place et base restauree depuis \
             {dump} (les modifications faites pendant la mise a jour, jusqu'a {s} s, sont \
             perdues)",
            dump = dump.display(),
        )));
    }
    Ok(finish_install(sys, paths, &units, from, to))
}

/// Succes acquis : unites retirees de la release supprimees (gardees
/// jusque-la pour le retour arriere), journal et copies retires.
fn finish_install(
    sys: &dyn System,
    paths: &Paths,
    units: &UnitJournal,
    from: Version,
    to: Version,
) -> Outcome {
    for u in &units.removed {
        if let Err(e) = fs::remove_file(paths.unit_dir.join(u)) {
            eprintln!("attention : unite retiree {u} non supprimee : {e}");
        }
    }
    if !units.removed.is_empty()
        && let Err(e) = sys.apply_units(&UnitChange::default())
    {
        eprintln!("attention : {e}");
    }
    let _ = fs::remove_file(paths.state_dir.join(JOURNAL));
    let _ = fs::remove_dir_all(paths.state_dir.join(PREVIOUS));
    Outcome::Updated { from, to }
}

/// Unites de l'archive comparees aux unites installees par Ciphera
/// ([`installed_units`]) : nouvelles (activees, demarrees si `WantedBy=`),
/// retirees (desactivees et arretees, etat d'activation note pour le
/// retour arriere), conservees (etat d'activation garde : une unite que
/// l'administrateur a desactivee le reste). Une unite deja presente mais
/// hors registre garde aussi son etat.
fn unit_changes(
    sys: &dyn System,
    paths: &Paths,
    role: Role,
    staged: &release::Staged,
) -> Result<(UnitJournal, UnitChange), UpdateError> {
    let old = installed_units(paths, role);
    let mut journal = UnitJournal::default();
    let mut change = UnitChange {
        stop: true,
        ..UnitChange::default()
    };
    for u in &old {
        if !staged.units.contains(u) {
            journal.removed.push(u.clone());
            change.disable.push(u.clone());
        }
    }
    journal.previous_enabled = sys
        .enabled_units(&journal.removed)
        .map_err(io_err("etat des unites retirees"))?;
    for u in &staged.units {
        if old.contains(u) || paths.unit_dir.join(u).exists() {
            continue;
        }
        let text = fs::read_to_string(staged.pkg.join("systemd").join(u))
            .map_err(io_err("unite de la release"))?;
        let (enabled, wanted) = install_section(&text);
        if !enabled {
            continue;
        }
        change.enable.push(u.clone());
        journal.added.push(u.clone());
        if wanted {
            change.start.push(u.clone());
        }
    }
    Ok((journal, change))
}

/// Agent installe, dont le mode `egress` charge le filtrage par nft.
const AGENT_BIN: &str = "/usr/local/bin/ciphera-agent";
const NFT_BIN: &str = "/usr/sbin/nft";

/// Paquet du systeme qui fournit un outil de l'hote (message d'erreur).
fn package_of(tool: &str) -> &str {
    match tool {
        NFT_BIN => "nftables",
        _ => "le paquet qui le fournit",
    }
}

/// Programmes lances par les unites de la release (`ExecStart*=`, prefixes
/// `+-!@:` retires) hors de Ciphera (`/usr/local`), et nft pour
/// `ciphera-agent egress` : chacun doit exister et etre executable sur
/// l'hote. Toutes les unites sont activees : meme une
/// unite dont une `ConditionPathExists=` est fausse a cet instant (l'agent,
/// Docker arrete ou pas encore installe) demarrera plus tard, donc l'outil
/// est exige dans tous les cas.
fn check_host_tools(paths: &Paths, staged: &release::Staged) -> Result<(), UpdateError> {
    let on_host = |p: &str| paths.root.join(p.trim_start_matches('/'));
    for unit in &staged.units {
        let path = staged.pkg.join("systemd").join(unit);
        let text = fs::read_to_string(&path).map_err(io_err("unite de la release"))?;
        for line in text.lines() {
            let Some((key, value)) = line.trim_start().split_once('=') else {
                continue;
            };
            if !key.trim_end().starts_with("ExecStart") {
                continue;
            }
            let mut words = value
                .trim_start()
                .trim_start_matches(['+', '-', '!', '@', ':'])
                .split_whitespace();
            let program = words.next().unwrap_or("");
            // Filtrage de la sortie : `ciphera-agent egress` lance nft.
            let program = if program == AGENT_BIN && words.next() == Some("egress") {
                NFT_BIN
            } else {
                program
            };
            if !program.starts_with('/') || program.starts_with("/usr/local/") {
                continue;
            }
            if !is_executable(&on_host(program)) {
                return Err(UpdateError::Refused(format!(
                    "{unit} exige {program}, absent de cette machine : installer {} puis relancer \
                     la mise a jour (rien n'est modifie)",
                    package_of(program)
                )));
            }
        }
    }
    Ok(())
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Version installee : `<share_dir>/VERSION` (ecrit par `install.sh` et par
/// l'updater), sinon celle de ce binaire (livre avec les autres).
pub fn installed(paths: &Paths) -> Version {
    fs::read_to_string(paths.share_dir.join(VERSION_FILE))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .or_else(|| Version::from_pkg(env!("CARGO_PKG_VERSION")))
        .unwrap_or(Version {
            major: 0,
            minor: 0,
            patch: 0,
        })
}

fn check_newer(from: Version, to: Version, allow_downgrade: bool) -> Result<(), UpdateError> {
    if to > from || allow_downgrade {
        Ok(())
    } else {
        Err(UpdateError::Refused(format!(
            "{to} n'est pas superieure a la version installee {from} \
             (retour arriere : ciphera-cli updater --version {to} --allow-downgrade, en root)"
        )))
    }
}

/// Groupe `name` dans `<root>/etc/group` (`nom:x:gid:membres`).
fn group_id(paths: &Paths, name: &str) -> Option<u32> {
    let text = fs::read_to_string(paths.root.join("etc/group")).ok()?;
    text.lines().find_map(|line| {
        let mut f = line.split(':');
        (f.next()? == name).then_some(())?;
        f.nth(1)?.parse().ok()
    })
}

/// Cle des demandes (`<config_dir>/update-hmac.key`), creee si elle manque
/// (`root:ciphera 0640`, voir [`shared::update::ensure_key`]). Jamais
/// derivee de l'identite age de l'instance.
fn request_key(paths: &Paths) -> Result<RequestKey, UpdateError> {
    let path = paths.config_dir.join(KEY_FILE);
    let group = group_id(paths, SERVICE_GROUP);
    let (key, created) = shared::update::ensure_key(&path, group).map_err(|e| {
        UpdateError::Io(match e {
            KeyError::Refused(_) => format!(
                "{e} ({}) : le retirer, il sera recree a la prochaine execution",
                path.display()
            ),
            _ => format!("{e} ({})", path.display()),
        })
    })?;
    if created {
        match group {
            Some(_) => eprintln!("cle des demandes de mise a jour creee : {}", path.display()),
            None => eprintln!(
                "attention : cle des demandes de mise a jour creee ({}) sans le groupe \
                 {SERVICE_GROUP}, introuvable : le panneau ne pourra pas la lire",
                path.display()
            ),
        }
    }
    Ok(key)
}

/// Lit puis retire la demande ; `None` sans demande. La cle des demandes
/// est creee si elle manque, meme sans demande : lancer l'updater
/// (`systemctl start ciphera-updater.service`) suffit a la poser.
fn read_request(
    sys: &dyn System,
    paths: &Paths,
    progress: &Progress,
) -> Result<Option<Version>, UpdateError> {
    let key = request_key(paths);
    let bytes = match open_request(&paths.request) {
        Ok(mut file) => {
            let mut buf = Vec::new();
            let read = (&mut file)
                .take(MAX_REQUEST_BYTES + 1)
                .read_to_end(&mut buf);
            drop(file);
            let _ = fs::remove_file(&paths.request);
            read.map_err(|_| UpdateError::Ignored("demande illisible".into()))?;
            if buf.len() as u64 > MAX_REQUEST_BYTES {
                return Err(UpdateError::Ignored("demande trop longue".into()));
            }
            buf
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Sans demande, une cle illisible n'empeche pas la reprise.
            if let Err(e) = key {
                eprintln!("attention : {e}");
            }
            return Ok(None);
        }
        Err(_) => {
            let _ = fs::remove_file(&paths.request);
            return Err(UpdateError::Ignored(
                "demande illisible (fichier ordinaire attendu)".into(),
            ));
        }
    };
    let key = key?;
    UpdateRequest::from_json(&bytes)
        .inspect(|req| {
            // Version annoncee, non verifiee : sert seulement a rapprocher un
            // refus de la demande du panneau.
            if let Ok(to) = req.version.parse() {
                progress.requested_at.set(req.requested_at);
                progress.begin(to, installed(paths));
            }
        })
        .and_then(|req| req.verify(&*key, sys.now()))
        .map(Some)
        .map_err(|e| UpdateError::Ignored(e.to_string()))
}

/// Serveur distant : lit puis retire [`NODE_REQUEST_FILE`] ; `None` sans
/// demande. Fichier ordinaire de root (jamais suivi s'il est un lien), non
/// inscriptible par d'autres, une seule ligne `vX.Y.Z`. Pas de HMAC : le
/// dossier d'etat (root 0700) n'est ecrit que par root (l'assistant du
/// noeud, qui a deja valide la version).
fn read_node_request(paths: &Paths) -> Result<Option<Version>, UpdateError> {
    let path = paths.state_dir.join(NODE_REQUEST_FILE);
    let mut file = match open_request(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir(&path));
            return Err(UpdateError::Ignored(
                "demande du noeud illisible (fichier ordinaire attendu)".into(),
            ));
        }
    };
    let mut buf = Vec::new();
    let read = (&mut file)
        .take(MAX_NODE_REQUEST_BYTES + 1)
        .read_to_end(&mut buf);
    let trusted = file_owned_by_root(&file, paths.root_uid);
    drop(file);
    let _ = fs::remove_file(&path);
    if !trusted {
        return Err(UpdateError::Ignored(
            "demande du noeud refusee : fichier de root non inscriptible par d'autres attendu"
                .into(),
        ));
    }
    read.map_err(|_| UpdateError::Ignored("demande du noeud illisible".into()))?;
    if buf.len() as u64 > MAX_NODE_REQUEST_BYTES {
        return Err(UpdateError::Ignored("demande du noeud trop longue".into()));
    }
    std::str::from_utf8(&buf)
        .ok()
        .and_then(|t| t.strip_suffix('\n').unwrap_or(t).parse::<Version>().ok())
        .map(Some)
        .ok_or_else(|| UpdateError::Ignored("demande du noeud : version vX.Y.Z attendue".into()))
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn file_owned_by_root(file: &File, root_uid: u32) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        file.metadata()
            .is_ok_and(|m| m.uid() == root_uid && m.mode() & 0o022 == 0)
    }
    #[cfg(not(unix))]
    true
}

/// Ouvre la demande sans suivre de lien symbolique ni bloquer (une FIFO
/// deposee a sa place ne fige pas l'updater) ; fichier ordinaire de 4 Kio
/// au plus seulement.
fn open_request(path: &Path) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        opts.custom_flags(flags.bits() as i32);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("pas un fichier ordinaire"));
    }
    if meta.len() > MAX_REQUEST_BYTES {
        return Err(io::Error::other("demande trop longue"));
    }
    Ok(file)
}

/// Verrou exclusif. `wait` : attendre qu'il se libere ; sinon `None` s'il
/// est deja tenu.
/// Le fichier est en 0600 (root) : un autre compte ne peut pas l'ouvrir
/// pour tenir le verrou (la reprise croirait un updater actif), meme s'il
/// a ete cree avant par une execution manuelle avec un umask permissif.
/// Son dossier (`/run/ciphera`, normalement cree par systemd-tmpfiles) est
/// cree s'il manque avec le mode de `ciphera.tmpfiles.conf`.
fn lock(paths: &Paths, wait: bool) -> Result<Option<File>, UpdateError> {
    if let Some(dir) = paths.lock.parent() {
        create_dirs(dir, LOCK_DIR_MODE).map_err(io_err("dossier du verrou"))?;
    }
    let mut opts = fs::OpenOptions::new();
    opts.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = opts.open(&paths.lock).map_err(io_err("verrou"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(io_err("droits du verrou"))?;
    }
    if wait {
        file.lock().map_err(io_err("verrou"))?;
        return Ok(Some(file));
    }
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(io_err("verrou")(e)),
    }
}

fn reset_dir(dir: &Path) -> Result<(), UpdateError> {
    match fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_err("dossier de travail")(e)),
    }
    create_private_dir(dir)
}

/// Dossier 0700 (root) ; ses parents manquants en 0755.
fn create_private_dir(dir: &Path) -> Result<(), UpdateError> {
    create_dirs(dir, 0o755).map_err(io_err("creation d'un dossier"))?;
    set_mode(dir, 0o700).map_err(io_err("droits d'un dossier"))
}

/// Mode du dossier du verrou (`/run/ciphera`, `ciphera.tmpfiles.conf`).
const LOCK_DIR_MODE: u32 = 0o751;
/// Mode des dossiers de destination crees (binaires, unites, partage).
const PUBLIC_DIR_MODE: u32 = 0o755;

/// Cree `dir` et ses parents manquants avec exactement `mode` (pas celui
/// que laisserait le umask du shell root qui lance l'updater). Les dossiers
/// deja presents ne sont pas modifies.
fn create_dirs(dir: &Path, mode: u32) -> io::Result<()> {
    let mut missing = Vec::new();
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.as_os_str().is_empty() || fs::symlink_metadata(d).is_ok() {
            break;
        }
        missing.push(d);
        cur = d.parent();
    }
    for d in missing.into_iter().rev() {
        match fs::create_dir(d) {
            Ok(()) => set_mode(d, mode)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// `pg_dump` vers `<backup_dir>/<AAAAMMJJTHHMMSSZ>.sql.zst` (0600),
/// verifie (fin de `pg_dump`), avec sa fiche `<ts>.meta.json` (version
/// installee, derniere migration appliquee).
fn backup(sys: &dyn System, paths: &Paths, from: Version) -> Result<PathBuf, UpdateError> {
    create_private_dir(&paths.backup_dir)?;
    let ts = utc_stamp(sys.now());
    let name = format!("{ts}{BACKUP_SUFFIX}");
    let dest = paths.backup_dir.join(&name);
    let partial = paths.backup_dir.join(format!(".{name}.partial"));
    let meta_file = paths.backup_dir.join(format!("{ts}{META_SUFFIX}"));
    let result = File::create(&partial)
        .and_then(|f| {
            drop(f);
            set_mode(&partial, 0o600)
        })
        .and_then(|()| sys.pg_dump(&partial))
        .and_then(|()| decode_dump(&partial, &mut io::sink()))
        .and_then(|()| sys.latest_migration())
        .and_then(|migration| {
            let meta = BackupMeta {
                version: from.to_string(),
                migration,
            };
            let json = serde_json::to_vec(&meta).map_err(io::Error::other)?;
            write_synced(&meta_file, &json)?;
            set_mode(&meta_file, 0o600)
        })
        .and_then(|()| fs::rename(&partial, &dest))
        .and_then(|()| sync_dir(&paths.backup_dir));
    if let Err(e) = result {
        let _ = fs::remove_file(&partial);
        let _ = fs::remove_file(&meta_file);
        return Err(UpdateError::Backup(e.to_string()));
    }
    eprintln!("base sauvegardee : {}", dest.display());
    Ok(dest)
}

/// Garde les [`KEEP_BACKUPS`] sauvegardes les plus recentes (noms dates,
/// tries) ; `keep` n'est jamais retire. Les autres fichiers restent.
fn prune_backups(paths: &Paths, keep: &[&Path]) {
    let Ok(dir) = fs::read_dir(&paths.backup_dir) else {
        return;
    };
    let mut dumps: Vec<PathBuf> = dir
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .is_some_and(|n| n.ends_with(BACKUP_SUFFIX) && !n.starts_with('.'))
        })
        .collect();
    dumps.sort();
    let excess = dumps.len().saturating_sub(KEEP_BACKUPS);
    for old in dumps.into_iter().take(excess) {
        let same = |k: &&Path| {
            *k == old
                || matches!(
                    (fs::canonicalize(k), fs::canonicalize(&old)),
                    (Ok(a), Ok(b)) if a == b
                )
        };
        if keep.iter().any(same) {
            continue;
        }
        match fs::remove_file(&old) {
            Ok(()) => eprintln!("ancienne sauvegarde retiree : {}", old.display()),
            Err(e) => eprintln!("sauvegarde {} non retiree : {e}", old.display()),
        }
        if let Some(meta) = meta_path(&old) {
            let _ = fs::remove_file(meta);
        }
    }
}

/// Date UTC compacte (`20261123T101500Z`).
fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Jours -> date civile (algorithme de Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

/// Fichier a installer : source preparee, destination, droits.
struct Planned {
    src: PathBuf,
    dest: PathBuf,
    mode: u32,
}

/// Profil AppArmor de l'archive qui remplace le profil installe : la
/// variante du `apparmor_parser` de la machine. Rien si le profil n'est pas
/// installe (machine sans AppArmor) ou si l'archive n'a pas cette variante
/// (le profil installe reste alors en place).
fn apparmor_source(sys: &dyn System, paths: &Paths, staged: &release::Staged) -> Option<PathBuf> {
    if !paths.apparmor_dir.join(APPARMOR_PROFILE).is_file() {
        return None;
    }
    let variant = apparmor_variant(sys.apparmor_parser_major());
    if !staged.apparmor.iter().any(|a| a == variant) {
        eprintln!(
            "attention : profil AppArmor {variant} absent de l'archive, profil installe garde"
        );
        return None;
    }
    Some(staged.pkg.join("apparmor").join(variant))
}

fn plan(
    paths: &Paths,
    role: Role,
    staged: &release::Staged,
    apparmor: Option<PathBuf>,
    version_file: &Path,
    units_file: &Path,
) -> Vec<Planned> {
    let file = |src: PathBuf, dest: PathBuf, mode| Planned { src, dest, mode };
    // Binaires du role : jamais `ciphera` (plan de controle) sur un noeud.
    let mut plan: Vec<Planned> = role
        .binaries()
        .iter()
        .map(|b| file(staged.pkg.join("bin").join(b), paths.bin_dir.join(b), 0o755))
        .collect();
    plan.extend(
        staged
            .tools
            .iter()
            .map(|(src, dest)| file(src.clone(), paths.tools_dir.join(dest), 0o755)),
    );
    plan.extend(staged.units.iter().map(|u| {
        file(
            staged.pkg.join("systemd").join(u),
            paths.unit_dir.join(u),
            0o644,
        )
    }));
    plan.push(file(
        staged.pkg.join("systemd").join(role.tmpfiles()),
        paths.tmpfiles.clone(),
        0o644,
    ));
    // Surcharges du role (noeud : proxy sans redirection vers le panneau),
    // remplacees a chaque mise a jour et remises par le retour arriere.
    plan.extend(role.dropins().iter().map(|(src, dest)| {
        file(
            staged.pkg.join("systemd").join(src),
            paths.unit_dir.join(dest),
            0o644,
        )
    }));
    // Profil AppArmor remplace seulement s'il est installe (AppArmor actif,
    // voir install.sh), par la variante du parser de la machine.
    if let Some(src) = apparmor {
        plan.push(file(src, paths.apparmor_dir.join(APPARMOR_PROFILE), 0o644));
    }
    plan.extend(staged.containers.iter().map(|c| {
        file(
            staged.pkg.join("containers").join(c),
            paths.share_dir.join("containers").join(c),
            0o644,
        )
    }));
    // Registre des unites (remis par le retour arriere, comme le reste).
    plan.push(file(
        units_file.to_path_buf(),
        paths.share_dir.join(UNITS_FILE),
        0o644,
    ));
    // En dernier : la version ne change qu'une fois tout le reste en place.
    plan.push(file(
        version_file.to_path_buf(),
        paths.share_dir.join(VERSION_FILE),
        0o644,
    ));
    plan
}

/// Journal d'une mise a jour en cours : de quoi tout remettre en place.
#[derive(Serialize, Deserialize)]
struct Journal {
    from: String,
    to: String,
    entries: Vec<JournalEntry>,
    /// Sauvegarde de la base prise juste avant le remplacement ; `None` sur
    /// un noeud (aucune base).
    #[serde(default)]
    dump: Option<PathBuf>,
    /// La nouvelle version a pu tourner (ou la base a ete remplacee) : le
    /// retour arriere restaure aussi la base.
    #[serde(default)]
    started: bool,
    /// Unites ajoutees ou retirees (activation a defaire au retour arriere).
    #[serde(default)]
    units: UnitJournal,
}

#[derive(Serialize, Deserialize)]
struct JournalEntry {
    dest: PathBuf,
    /// Copie du fichier remplace ; `None` : fichier nouveau, a retirer.
    backup: Option<PathBuf>,
}

/// `<dossier>/.<nom><suffixe>` : fichier temporaire a cote de `dest`.
fn sibling(dest: &Path, suffix: &str) -> PathBuf {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    dest.with_file_name(format!(".{name}{suffix}"))
}

/// Copie `src` en `dest` avec `mode`, donnees ecrites sur disque.
fn copy_synced(src: &Path, dest: &Path, mode: u32) -> io::Result<()> {
    let _ = fs::remove_file(dest);
    let mut input = File::open(src)?;
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)?;
    io::copy(&mut input, &mut out)?;
    out.sync_all()?;
    drop(out);
    set_mode(dest, mode)
}

fn write_synced(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = sibling(path, NEW_SUFFIX);
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)?;
    // Le renommage lui-meme sur disque (journal : avant tout redemarrage).
    match path.parent() {
        Some(dir) => sync_dir(dir),
        None => Ok(()),
    }
}

/// Ecrit le dossier sur disque (entrees creees, renommees ou retirees).
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

fn current_mode(path: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).map_or(0o644, |m| m.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0o644
    }
}

fn replace(
    paths: &Paths,
    plan: &[Planned],
    from: Version,
    to: Version,
    dump: Option<&Path>,
    units: &UnitJournal,
) -> Result<(), UpdateError> {
    // Copies des fichiers actuels, puis journal : avant toute modification.
    let previous = paths.state_dir.join(PREVIOUS);
    reset_dir(&previous)?;
    let mut entries = Vec::with_capacity(plan.len());
    for (i, p) in plan.iter().enumerate() {
        let backup = match fs::symlink_metadata(&p.dest) {
            Ok(m) if m.is_file() => {
                let copy = previous.join(i.to_string());
                copy_synced(&p.dest, &copy, current_mode(&p.dest))
                    .map_err(io_err("copie des fichiers actuels"))?;
                Some(copy)
            }
            Ok(_) => {
                return Err(UpdateError::Io(format!(
                    "{} n'est pas un fichier ordinaire : refuse",
                    p.dest.display()
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(io_err("lecture des fichiers actuels")(e)),
        };
        entries.push(JournalEntry {
            dest: p.dest.clone(),
            backup,
        });
    }
    let journal = Journal {
        from: from.to_string(),
        to: to.to_string(),
        entries,
        dump: dump.map(Path::to_path_buf),
        started: false,
        units: units.clone(),
    };
    write_journal(paths, &journal).map_err(io_err("journal"))?;

    // Nouveaux fichiers prepares a cote des anciens, puis renommes.
    for p in plan {
        if let Some(dir) = p.dest.parent() {
            create_dirs(dir, PUBLIC_DIR_MODE).map_err(io_err("dossier de destination"))?;
        }
        copy_synced(&p.src, &sibling(&p.dest, NEW_SUFFIX), p.mode)
            .map_err(io_err("preparation des nouveaux fichiers"))?;
    }
    // Des le premier renommage, un nouveau binaire peut tourner (relance
    // automatique) et migrer la base : le journal le note, sur disque, avant.
    mark_started(paths).map_err(io_err("journal"))?;
    for p in plan {
        fs::rename(sibling(&p.dest, NEW_SUFFIX), &p.dest)
            .map_err(io_err("remplacement des fichiers"))?;
    }
    sync_dirs(plan.iter().filter_map(|p| p.dest.parent()));
    eprintln!("fichiers de {to} en place (precedents : {from})");
    Ok(())
}

/// Journal illisible : mis de cote (`journal.json.corrupt`) avec une
/// erreur visible, pour ne pas bloquer les mises a jour suivantes.
fn read_journal(paths: &Paths) -> Result<Journal, UpdateError> {
    let path = paths.state_dir.join(JOURNAL);
    let bytes = fs::read(&path).map_err(io_err("journal"))?;
    serde_json::from_slice(&bytes).map_err(|_| {
        let corrupt = paths.state_dir.join(format!("{JOURNAL}.corrupt"));
        let moved = fs::rename(&path, &corrupt).and_then(|()| sync_dir(&paths.state_dir));
        UpdateError::Io(match moved {
            Ok(()) => format!(
                "journal de mise a jour illisible, mis de cote dans {} : verifier a la main \
                 les fichiers de Ciphera (copies dans {}) et la version installee",
                corrupt.display(),
                paths.state_dir.join(PREVIOUS).display()
            ),
            Err(e) => format!(
                "journal de mise a jour illisible ({}) : {e}",
                path.display()
            ),
        })
    })
}

fn write_journal(paths: &Paths, journal: &Journal) -> io::Result<()> {
    let json = serde_json::to_vec(journal).map_err(io::Error::other)?;
    write_synced(&paths.state_dir.join(JOURNAL), &json)
}

/// Note dans le journal que la base peut changer a partir d'ici.
fn mark_started(paths: &Paths) -> io::Result<()> {
    let mut journal = read_journal(paths).map_err(|e| io::Error::other(e.to_string()))?;
    journal.started = true;
    write_journal(paths, &journal)
}

fn sync_dirs<'a>(dirs: impl Iterator<Item = &'a Path>) {
    #[cfg(unix)]
    for dir in dirs {
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = dirs;
}

/// Remet en place les fichiers du journal et, si la nouvelle version a pu
/// tourner, la base sauvegardee avant la mise a jour ; retire le journal.
/// `live` : services en marche (arretes avant, relances apres) ; sinon
/// demarrage de la machine, avant les services. Le journal reste si un
/// fichier ou la base n'a pas pu etre remis : la prochaine execution
/// reessaie. La sauvegarde decompressee (`restore.sql`) est effacee en
/// sortie dans tous les cas ([`RestoreSql`]).
fn restore(sys: &dyn System, paths: &Paths, role: Role, live: bool) -> Result<(), UpdateError> {
    let path = paths.state_dir.join(JOURNAL);
    let journal = read_journal(paths)?;
    // Sauvegarde verifiee avant de toucher a quoi que ce soit (aucune base
    // sur un noeud : pas de sauvegarde au journal).
    let sql: Option<RestoreSql> = match (role, journal.dump.as_deref()) {
        (Role::Control, Some(dump)) if journal.started => {
            Some(prepare_restore(paths, dump).map_err(|e| {
                UpdateError::Io(format!(
                    "{e} ; rien n'est modifie, journal garde ({}) : restaurer la base a la main",
                    path.display()
                ))
            })?)
        }
        (Role::Control, None) if journal.started => {
            return Err(UpdateError::Io(format!(
                "journal sans sauvegarde de la base ; rien n'est modifie, journal garde ({}) : \
                 restaurer a la main",
                path.display()
            )));
        }
        _ => None,
    };
    if live
        && sql.is_some()
        && let Err(e) = sys.stop_services()
    {
        return Err(UpdateError::Io(format!(
            "arret des services impossible ({e}) : base non restauree, journal garde \
             (relancer `systemctl start ciphera-updater.service`)"
        )));
    }
    // Unites nouvelles desactivees (arretees si en marche) avant que leurs
    // fichiers ne soient retires.
    let u = &journal.units;
    if !u.added.is_empty()
        && let Err(e) = sys.apply_units(&UnitChange {
            disable: u.added.clone(),
            stop: live,
            ..UnitChange::default()
        })
    {
        eprintln!("desactivation des unites nouvelles en echec : {e}");
    }
    let mut failed = false;
    for e in &journal.entries {
        let _ = fs::remove_file(sibling(&e.dest, NEW_SUFFIX));
        let result = match &e.backup {
            Some(copy) => {
                let tmp = sibling(&e.dest, RESTORE_SUFFIX);
                copy_synced(copy, &tmp, current_mode(copy)).and_then(|()| fs::rename(&tmp, &e.dest))
            }
            None => match fs::remove_file(&e.dest) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            },
        };
        if let Err(err) = result {
            eprintln!("retour arriere de {} impossible : {err}", e.dest.display());
            failed = true;
        }
    }
    sync_dirs(journal.entries.iter().filter_map(|e| e.dest.parent()));
    if failed {
        return Err(UpdateError::Io(
            "retour arriere incomplet : relancer `systemctl start ciphera-updater.service`".into(),
        ));
    }
    if let Some(sql) = sql {
        let restored = sys.restore_db(sql.path());
        drop(sql);
        let dump = journal.dump.as_deref().unwrap_or(Path::new("?"));
        if let Err(e) = restored {
            return Err(UpdateError::Io(format!(
                "restauration de la base depuis {} en echec : {e} (le journal est garde : \
                 relancer `systemctl start ciphera-updater.service`)",
                dump.display()
            )));
        }
        eprintln!("base restauree depuis {}", dump.display());
    }
    // Unites retirees qui etaient activees : reactivees, et redemarrees si
    // les services tournent. Les autres gardent leur etat.
    {
        let change = UnitChange {
            enable: u.previous_enabled.clone(),
            start: if live {
                u.previous_enabled.clone()
            } else {
                Vec::new()
            },
            ..UnitChange::default()
        };
        if (!change.is_empty() || !u.added.is_empty())
            && let Err(e) = sys.apply_units(&change)
        {
            eprintln!("reactivation des unites precedentes en echec : {e}");
        }
    }
    if live {
        let restarted = match role {
            Role::Control => sys.restart_services(),
            Role::Node => sys.restart_node_services(),
        };
        if let Err(e) = restarted {
            eprintln!("redemarrage des services apres le retour arriere en echec : {e}");
        }
    }
    let _ = fs::remove_file(&path);
    let _ = sync_dir(&paths.state_dir);
    let _ = fs::remove_dir_all(paths.state_dir.join(PREVIOUS));
    eprintln!(
        "{} remise en place (au lieu de {})",
        journal.from, journal.to
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dossiers manquants crees avec le mode demande (pas celui du umask),
    /// dossiers existants laisses tels quels.
    #[cfg(unix)]
    #[test]
    fn missing_dirs_get_the_requested_mode() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("ciphera-dirs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let leaf = root.join("a/b/c");
        create_dirs(&leaf, 0o751).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        for d in [root.join("a"), root.join("a/b"), leaf.clone()] {
            assert_eq!(mode(&d), 0o751, "{}", d.display());
        }
        assert_eq!(mode(&root), 0o700, "dossier existant modifie");
        create_dirs(&leaf, 0o700).unwrap();
        assert_eq!(mode(&leaf), 0o751, "dossier existant modifie");
        let _ = fs::remove_dir_all(&root);
    }

    /// La sauvegarde decompressee est reecrite a zero avant d'etre retiree :
    /// lu par un descripteur ouvert avant, le fichier ne montre plus que
    /// des zeros.
    #[test]
    fn restore_sql_is_zeroed_then_removed() {
        use std::io::{Seek, SeekFrom};
        let root = std::env::temp_dir().join(format!("ciphera-scrub-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let sql = root.join(RESTORE_SQL);
        let data = b"INSERT INTO secrets VALUES ('donnee');\n".repeat(5000);
        fs::write(&sql, &data).unwrap();
        let mut held = File::open(&sql).unwrap();
        drop(RestoreSql(sql.clone()));
        assert!(!sql.exists(), "restore.sql retire");
        let mut left = Vec::new();
        held.seek(SeekFrom::Start(0)).unwrap();
        held.read_to_end(&mut left).unwrap();
        assert_eq!(left.len(), data.len());
        assert!(left.iter().all(|b| *b == 0), "contenu reecrit a zero");
        drop(held);
        // Absent : rien a faire, aucune erreur.
        scrub_restore_sql(&sql);
        let _ = fs::remove_dir_all(&root);
    }

    /// `restore.sql` lien dur vers un autre fichier (pose par un tiers) :
    /// seulement retire, l'autre fichier garde son contenu.
    #[cfg(unix)]
    #[test]
    fn hard_linked_restore_sql_is_only_unlinked() {
        let root = std::env::temp_dir().join(format!("ciphera-scrub-ln-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let other = root.join("fichier-d-un-autre");
        fs::write(&other, b"contenu a garder").unwrap();
        let sql = root.join(RESTORE_SQL);
        fs::hard_link(&other, &sql).unwrap();
        drop(RestoreSql(sql.clone()));
        assert!(!sql.exists(), "restore.sql retire");
        assert_eq!(fs::read(&other).unwrap(), b"contenu a garder");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn service_group_is_read_from_etc_group() {
        let root = std::env::temp_dir().join(format!("ciphera-group-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("etc")).unwrap();
        let paths = Paths::under(&root);
        assert_eq!(group_id(&paths, "ciphera"), None);
        fs::write(
            root.join("etc/group"),
            "root:x:0:\nciphera-agent:x:997:\nciphera:x:998:\nautre:x:abc:\n",
        )
        .unwrap();
        assert_eq!(group_id(&paths, "ciphera"), Some(998));
        assert_eq!(group_id(&paths, "ciphera-agent"), Some(997));
        assert_eq!(group_id(&paths, "autre"), None);
        assert_eq!(group_id(&paths, "cipher"), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn utc_stamps() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(1_800_000_000), "20270115T080000Z");
        assert_eq!(utc_stamp(951_782_400), "20000229T000000Z");
        assert_eq!(utc_stamp(1_795_426_496), "20261123T093456Z");
    }

    /// `install.sh` du depot ne porte aucune cle : `install/release-script.sh`
    /// y injecte les cles de `install/ciphera.pub` (celles integrees ici) a la
    /// release.
    #[test]
    fn embedded_keys_are_injected_into_install_sh_at_release() {
        let install = include_str!("../../../install/install.sh");
        let keys = embedded_pubkeys();
        assert!(!keys.is_empty() && keys.len() <= 3, "{keys:?}");
        for key in &keys {
            assert!(key.starts_with("RW") && key.len() == 56, "{key}");
            assert!(
                !install.contains(key.as_str()),
                "cle ecrite en dur dans install.sh"
            );
        }
        let lines: Vec<&str> = install
            .lines()
            .filter(|l| l.starts_with("CIPHERA_PUBKEYS="))
            .collect();
        assert_eq!(lines, ["CIPHERA_PUBKEYS='@CIPHERA_RELEASE_PUBKEYS@'"]);
    }
}
