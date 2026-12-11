//! Proprietaire des fichiers ecrits par root pour un compte de service
//! (`ciphera init`, `ciphera-agent join`) : par descripteur, sans jamais
//! suivre de lien symbolique.

#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

/// Change le proprietaire de chaque chemin pour le compte `owner` ; un
/// avertissement (rien de secret) si ce n'est pas fait : pas root, compte
/// introuvable, lien ou chemin refuse. S'arrete au premier refus.
#[cfg(unix)]
pub fn chown_all(paths: &[PathBuf], owner: &str) -> Option<String> {
    if !running_as_root() {
        return Some(format!(
            "pas root : proprietaire des fichiers non change (attendu : {owner})"
        ));
    }
    let Some((uid, gid)) = account_ids(owner) else {
        return Some(format!(
            "utilisateur {owner} introuvable : proprietaire des fichiers non change"
        ));
    };
    for p in paths {
        if chown_nofollow(p, Some(uid), Some(gid)).is_err() {
            return Some(format!(
                "changement de proprietaire impossible pour {}",
                p.display()
            ));
        }
    }
    None
}

#[cfg(not(unix))]
pub fn chown_all(_paths: &[PathBuf], owner: &str) -> Option<String> {
    Some(format!(
        "proprietaire {owner} non applique : plateforme sans comptes Unix"
    ))
}

/// Ouvre `path` sans jamais suivre de lien symbolique (le dernier element ne
/// doit pas en etre un) : fichier ordinaire ou dossier seulement.
#[cfg(unix)]
pub fn open_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)?;
    let kind = file.metadata()?.file_type();
    if !kind.is_file() && !kind.is_dir() {
        return Err(std::io::Error::other("ni fichier ni dossier"));
    }
    Ok(file)
}

/// Change le proprietaire de `path` par son descripteur (`fchown`), ouvert
/// sans suivre de lien : un lien pose a la place d'un fichier est refuse au
/// lieu de faire changer le proprietaire de sa cible.
#[cfg(unix)]
pub fn chown_nofollow(path: &Path, uid: Option<u32>, gid: Option<u32>) -> std::io::Result<()> {
    let file = open_nofollow(path)?;
    std::os::unix::fs::fchown(&file, uid, gid)
}

/// `(uid, gid)` du compte systeme `name`, lu dans `/etc/passwd` ; `None`
/// s'il est introuvable ou hors Unix.
pub fn account_ids(name: &str) -> Option<(u32, u32)> {
    #[cfg(unix)]
    {
        let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
        passwd.lines().find_map(|line| {
            let mut f = line.split(':');
            (f.next()? == name).then_some(())?;
            let uid = f.nth(1)?.parse().ok()?;
            let gid = f.next()?.parse().ok()?;
            Some((uid, gid))
        })
    }
    #[cfg(not(unix))]
    {
        let _ = name;
        None
    }
}

/// UID effectif 0, lu par l'appel systeme `geteuid` (fiable meme si `/proc`
/// est absent ou illisible).
#[cfg(unix)]
pub fn running_as_root() -> bool {
    rustix::process::geteuid().is_root()
}

#[cfg(not(unix))]
pub fn running_as_root() -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    /// Meme reponse que `id -u` : l'UID effectif, pas une lecture de `/proc`.
    #[test]
    fn running_as_root_matches_the_effective_uid() {
        let out = std::process::Command::new("id")
            .arg("-u")
            .output()
            .expect("id -u");
        let uid = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        assert_eq!(
            super::running_as_root(),
            uid == "0",
            "uid effectif different de id -u"
        );
    }
}
