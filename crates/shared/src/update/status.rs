//! Avancement d'une mise a jour demandee depuis le panneau
//! (`/var/lib/ciphera/update-status.json`, a cote de la demande).
//!
//! Ecrit par l'updater (root) a chaque etape, de facon atomique (temporaire
//! cree en `O_EXCL`/`O_NOFOLLOW`, donnees sur disque, renommage), en
//! `root:ciphera 0640` : le plan de controle le lit, sans pouvoir l'ecrire.
//! Le dossier appartient au compte `ciphera`, qui peut donc remplacer le
//! fichier : pour le plan de controle, c'est une donnee non fiable (taille
//! bornee, lecture stricte, `detail` nettoye et borne, rapproche de la
//! derniere demande journalisee).

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::Version;

/// Nom du fichier, dans [`super::REQUEST_DIR`].
pub const STATUS_FILE: &str = "update-status.json";
/// Taille maximale du fichier lu.
pub const MAX_STATUS_BYTES: u64 = 2048;
/// Longueur maximale de `detail` (caracteres).
pub const MAX_DETAIL_CHARS: usize = 200;

/// Etape de la mise a jour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    /// Demande lue et verifiee.
    Requested,
    /// Telechargement de la release.
    Downloading,
    /// Verification (signature, empreintes, outils de l'hote).
    Verifying,
    /// Sauvegarde de la base.
    BackingUp,
    /// Remplacement des fichiers.
    Installing,
    /// Redemarrage des services, attente de `/api/health`.
    Restarting,
    /// Fenetre de stabilite des services.
    Stabilizing,
    /// Nouvelle version en place et stable.
    Done,
    /// Nouvelle version retiree, version precedente remise (cause dans
    /// `detail`).
    RolledBack,
    /// Refusee avant toute modification (version, HMAC, signature…).
    Refused,
    /// Echec dont le retour arriere n'a pas abouti : intervention
    /// necessaire (`journalctl -u ciphera-updater.service`). Ni retour a la
    /// version precedente ni « rien n'a change » ne peut etre affirme.
    Failed,
}

impl UpdateState {
    /// Etat final : l'updater a fini.
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Self::Done | Self::RolledBack | Self::Refused | Self::Failed
        )
    }
}

/// Contenu de `update-status.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateStatus {
    /// Version visee (`vX.Y.Z`).
    pub version: String,
    /// Version installee au depart (`vX.Y.Z`).
    pub from: String,
    /// Date de la demande (secondes Unix, celle signee dans la demande) :
    /// le plan de controle rapproche l'avancement de la demande par
    /// egalite.
    pub requested_at: u64,
    pub state: UpdateState,
    /// Date de l'etape (secondes Unix).
    pub at: u64,
    /// Cause courte (echec), sans secret ni chemin.
    #[serde(default)]
    pub detail: String,
}

/// Caracteres invisibles ou de controle du sens d'ecriture (retires de
/// `detail`, comme les caracteres de controle).
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

/// `detail` nettoye : caracteres de controle et invisibles retires, espaces
/// resserres, [`MAX_DETAIL_CHARS`] caracteres au plus.
pub fn clean_detail(text: &str) -> String {
    let kept: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !invisible(*c))
        .collect();
    kept.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_DETAIL_CHARS)
        .collect()
}

impl UpdateStatus {
    pub fn new(
        version: Version,
        from: Version,
        requested_at: u64,
        state: UpdateState,
        at: u64,
        detail: &str,
    ) -> Self {
        UpdateStatus {
            version: version.to_string(),
            from: from.to_string(),
            requested_at,
            state,
            at,
            detail: clean_detail(detail),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("serialisation d'une structure simple")
    }

    /// Lecture stricte : [`MAX_STATUS_BYTES`] octets au plus, champs connus
    /// seulement, versions au format `vX.Y.Z`, `detail` nettoye. Sinon
    /// `None`.
    pub fn parse(bytes: &[u8]) -> Option<UpdateStatus> {
        if bytes.len() as u64 > MAX_STATUS_BYTES {
            return None;
        }
        let mut status: UpdateStatus = serde_json::from_slice(bytes).ok()?;
        status.version.parse::<Version>().ok()?;
        status.from.parse::<Version>().ok()?;
        status.detail = clean_detail(&status.detail);
        Some(status)
    }
}

/// Ecrit `status` dans `path` de facon atomique : temporaire
/// `.update-status.json.tmp` du meme dossier (ancien temporaire retire, cree
/// en 0600, `O_EXCL`, `O_NOFOLLOW`), groupe `group` et 0640 par le
/// descripteur (0600 sans groupe), donnees sur disque, renommage, puis le
/// dossier sur disque. Le renommage remplace le nom sans suivre de lien.
pub fn write_status(path: &Path, status: &UpdateStatus, group: Option<u32>) -> io::Result<()> {
    let tmp = path.with_file_name(format!(".{STATUS_FILE}.tmp"));
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let mut file = opts.open(&tmp)?;
    let written = file
        .write_all(status.to_json().as_bytes())
        .and_then(|()| super::share_key(&file, group))
        .and_then(|()| file.sync_all());
    drop(file);
    let published = written.and_then(|()| fs::rename(&tmp, path));
    if published.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    published?;
    super::sync_parent(path);
    Ok(())
}

/// Lit `path` sans suivre de lien ni bloquer : fichier ordinaire a un seul
/// lien, [`MAX_STATUS_BYTES`] octets au plus, proprietaire root (ou
/// l'utilisateur courant : tests), sans ecriture pour le groupe ni les
/// autres ; puis [`UpdateStatus::parse`]. Sinon `None`.
pub fn read_status(path: &Path) -> Option<UpdateStatus> {
    let file = super::open_key(path).ok()?;
    check_status_file(&file)?;
    let mut buf = Vec::new();
    file.take(MAX_STATUS_BYTES + 1).read_to_end(&mut buf).ok()?;
    UpdateStatus::parse(&buf)
}

fn check_status_file(file: &File) -> Option<()> {
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_STATUS_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1
            || !super::key_owner_ok(meta.uid(), rustix::process::geteuid().as_raw())
            || meta.mode() & 0o022 != 0
        {
            return None;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        s.parse().unwrap()
    }

    struct Tmp(std::path::PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let dir = std::env::temp_dir().join(format!(
                "ciphera-status-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Tmp(dir)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn states_serialize_in_snake_case_and_only_three_are_final() {
        let s = UpdateStatus::new(
            v("v0.2.0"),
            v("v0.1.0"),
            1_799_999_990,
            UpdateState::BackingUp,
            1_800_000_000,
            "",
        );
        assert_eq!(
            s.to_json(),
            r#"{"version":"v0.2.0","from":"v0.1.0","requested_at":1799999990,"state":"backing_up","at":1800000000,"detail":""}"#
        );
        let finals: Vec<_> = [
            UpdateState::Requested,
            UpdateState::Downloading,
            UpdateState::Verifying,
            UpdateState::BackingUp,
            UpdateState::Installing,
            UpdateState::Restarting,
            UpdateState::Stabilizing,
            UpdateState::Done,
            UpdateState::RolledBack,
            UpdateState::Refused,
            UpdateState::Failed,
        ]
        .into_iter()
        .filter(|s| s.is_final())
        .collect();
        assert_eq!(
            finals,
            [
                UpdateState::Done,
                UpdateState::RolledBack,
                UpdateState::Refused,
                UpdateState::Failed
            ]
        );
    }

    #[test]
    fn parse_is_strict_and_bounded() {
        let good = br#"{"version":"v0.2.0","from":"v0.1.0","requested_at":4,"state":"done","at":5,"detail":"ok"}"#;
        let s = UpdateStatus::parse(good).unwrap();
        assert_eq!(s.state, UpdateState::Done);
        assert_eq!(s.detail, "ok");
        // Champ inconnu, etat inconnu, version invalide, JSON coupe : rejetes.
        for bad in [
            &br#"{"version":"v0.2.0","from":"v0.1.0","requested_at":4,"state":"done","at":5,"x":1}"#[..],
            br#"{"version":"v0.2.0","from":"v0.1.0","requested_at":4,"state":"fini","at":5}"#,
            br#"{"version":"0.2","from":"v0.1.0","requested_at":4,"state":"done","at":5}"#,
            br#"{"version":"v0.2.0","from":"<b>","state":"done","at":5}"#,
            br#"{"version":"v0.2.0","from":"v0.1.0","requested_at":4,"state":"done","at":-1}"#,
            br#"{"version":"v0.2.0","from":"v0.1.0","sta"#,
            // Sans la date de la demande.
            br#"{"version":"v0.2.0","from":"v0.1.0","state":"done","at":5}"#,
            b"\xff\xfe",
        ] {
            assert_eq!(
                UpdateStatus::parse(bad),
                None,
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        // Trop long, meme valide.
        let pad = " ".repeat(MAX_STATUS_BYTES as usize);
        let long = format!(
            r#"{{"version":"v0.2.0","from":"v0.1.0","requested_at":4,"state":"done","at":5{pad}}}"#
        );
        assert_eq!(UpdateStatus::parse(long.as_bytes()), None);
    }

    #[test]
    fn detail_is_cleaned_and_bounded() {
        assert_eq!(
            clean_detail("ligne 1\nligne\u{0007} 2\u{200B}\u{202E}\u{FEFF}  fin\r\n"),
            "ligne 1 ligne 2 fin"
        );
        assert_eq!(
            clean_detail(&"é".repeat(500)).chars().count(),
            MAX_DETAIL_CHARS
        );
        let raw = format!(
            r#"{{"version":"v0.2.0","from":"v0.1.0","requested_at":4,"state":"rolled_back","at":5,"detail":"a\u0000b\u2066c{}"}}"#,
            "x".repeat(400)
        );
        let s = UpdateStatus::parse(raw.as_bytes()).unwrap();
        assert!(s.detail.starts_with("abc"), "{}", s.detail);
        assert_eq!(s.detail.chars().count(), MAX_DETAIL_CHARS);
    }

    #[test]
    fn write_replaces_atomically_and_reads_back() {
        let tmp = Tmp::new("write");
        let path = tmp.0.join(STATUS_FILE);
        let first = UpdateStatus::new(v("v0.2.0"), v("v0.1.0"), 7, UpdateState::Downloading, 1, "");
        write_status(&path, &first, None).unwrap();
        assert_eq!(read_status(&path), Some(first));
        // Ancien temporaire (arret brutal) retire, puis remplace d'un coup.
        fs::write(tmp.0.join(format!(".{STATUS_FILE}.tmp")), b"{partiel").unwrap();
        let done = UpdateStatus::new(v("v0.2.0"), v("v0.1.0"), 7, UpdateState::Done, 2, "");
        write_status(&path, &done, None).unwrap();
        assert_eq!(read_status(&path), Some(done));
        let left: Vec<_> = fs::read_dir(&tmp.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, [STATUS_FILE], "aucun temporaire laisse");
        // Absent, corrompu, trop long : rien.
        assert_eq!(read_status(&tmp.0.join("absent.json")), None);
        fs::write(&path, b"{pas du json").unwrap();
        assert_eq!(read_status(&path), None);
        fs::write(&path, vec![b' '; MAX_STATUS_BYTES as usize + 1]).unwrap();
        assert_eq!(read_status(&path), None);
    }

    /// Groupe pose par le descripteur, 0640 : lisible par le groupe,
    /// jamais ecrivable par lui. Un lien symbolique a la place du temporaire
    /// n'est pas suivi ; un fichier ecrivable par le groupe, ou un lien, est
    /// refuse a la lecture.
    #[cfg(unix)]
    #[test]
    fn written_file_is_group_readable_only_and_links_are_refused() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let tmp = Tmp::new("mode");
        let path = tmp.0.join(STATUS_FILE);
        let gid = fs::metadata(&tmp.0).unwrap().gid();
        let s = UpdateStatus::new(v("v0.2.0"), v("v0.1.0"), 7, UpdateState::Installing, 1, "");
        // Lien pose a la place du temporaire : retire, jamais suivi.
        let target = tmp.0.join("cible");
        fs::write(&target, b"intact").unwrap();
        std::os::unix::fs::symlink(&target, tmp.0.join(format!(".{STATUS_FILE}.tmp"))).unwrap();
        write_status(&path, &s, Some(gid)).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"intact");
        let meta = fs::metadata(&path).unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o640);
        assert_eq!(meta.gid(), gid);
        assert_eq!(read_status(&path), Some(s.clone()));
        // Sans groupe : 0600.
        write_status(&path, &s, None).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
        // Ecrivable par le groupe : refuse.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o660)).unwrap();
        assert_eq!(read_status(&path), None);
        // Lien symbolique a la place du fichier : refuse.
        fs::remove_file(&path).unwrap();
        let real = tmp.0.join("vrai.json");
        fs::write(&real, s.to_json()).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert_eq!(read_status(&path), None);
    }
}
