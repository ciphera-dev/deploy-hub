//! Fichiers du depot montes en lecture seule par un service Compose
//! (`./chemin:/cible:ro`).
//!
//! Le depot clone n'existe plus apres le build : le build copie chaque
//! chemin monte (resolu dans le depot par `confine`, liens symboliques
//! compris) dans `<files_dir>/<deploiement du build>/<n>`, et l'ensemble
//! enregistre ne designe que `MARKER<n>`. Au deploiement, `ComposePlan`
//! remplace ce repere par la copie, montee en lecture seule. Jamais le
//! depot lui-meme, jamais un autre chemin de l'hote.
//!
//! Copie : dossiers 0755, fichiers 0644 (bit d'execution retire),
//! proprietaire le compte de l'agent ; liens symboliques, sockets, tubes et
//! peripheriques jamais copies (ignores, comptes dans `Copied::skipped` et
//! dans le budget) ; fichiers ouverts avec `O_NOFOLLOW` ; `MAX_BYTES`
//! octets et `MAX_ENTRIES` entrees au plus pour tout le build ; `MAX_DEPTH`
//! niveaux ; dossiers lus en flux. Le depot clone appartient a l'agent
//! (0700) et rien ne l'ecrit pendant la copie.
//!
//! Duree de vie : celle de l'ensemble Compose du deploiement du build
//! (`StateDb::put_bundle` / `remove_bundle`) : un rollback vers ce build
//! retrouve ses fichiers ; ils partent avec l'ensemble (retention,
//! suppression du deploiement ou du projet), et le balayage horaire retire
//! ceux dont l'ensemble n'existe plus.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use shared::ids::DeploymentId;

/// Source d'un montage dans l'ensemble enregistre : `ciphera-files/<n>`.
pub const MARKER: &str = "ciphera-files/";
/// Octets copies au plus par build.
pub const MAX_BYTES: u64 = 64 << 20;
/// Entrees (fichiers et dossiers) copiees au plus par build.
pub const MAX_ENTRIES: usize = 4096;
/// Profondeur au plus d'un dossier copie.
pub const MAX_DEPTH: usize = 32;

/// Repere de la copie `n`.
pub fn marker(n: usize) -> String {
    format!("{MARKER}{n}")
}

/// Numero d'un repere (`ciphera-files/<n>`, `n` decimal sans zero en tete,
/// inferieur a `MAX_ENTRIES`).
pub fn parse_marker(s: &str) -> Option<usize> {
    let digits = s.strip_prefix(MARKER)?;
    let canonical = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'));
    if !canonical {
        return None;
    }
    digits.parse().ok().filter(|n| *n < MAX_ENTRIES)
}

/// Dossier des copies du build du deploiement `id`.
pub fn build_dir(files_dir: &Path, id: DeploymentId) -> PathBuf {
    files_dir.join(id.to_string())
}

/// Supprime les copies du build `id` (sans suivre de lien symbolique).
pub fn remove(files_dir: &Path, id: DeploymentId) {
    remove_dir(&build_dir(files_dir, id));
}

/// Supprime `dir` s'il existe (sans suivre de lien symbolique).
pub fn remove_dir(dir: &Path) {
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => {
            if let Err(e) = std::fs::remove_dir_all(dir) {
                tracing::warn!("suppression de {} : {e}", dir.display());
            }
        }
        Ok(_) => {
            let _ = std::fs::remove_file(dir);
        }
        Err(_) => {}
    }
}

/// Deploiements dont des copies existent sous `files_dir` (entrees dont le
/// nom est un identifiant de deploiement canonique).
pub fn build_ids(files_dir: &Path) -> Vec<DeploymentId> {
    let Ok(entries) = std::fs::read_dir(files_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let id: DeploymentId = name.parse().ok()?;
            (id.to_string() == name).then_some(id)
        })
        .collect()
}

/// Reste du budget d'un build.
#[derive(Debug)]
pub struct Budget {
    bytes: u64,
    entries: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            bytes: MAX_BYTES,
            entries: MAX_ENTRIES,
        }
    }
}

impl Budget {
    fn entry(&mut self) -> Result<(), String> {
        self.entries = self.entries.checked_sub(1).ok_or_else(|| {
            format!(
                "plus de {MAX_ENTRIES} fichiers et dossiers a copier : montez un dossier plus petit"
            )
        })?;
        Ok(())
    }
}

/// Bilan d'une copie.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Copied {
    pub files: usize,
    pub bytes: u64,
    /// Liens symboliques et fichiers speciaux ignores.
    pub skipped: usize,
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// Dossier prive (0700) cree s'il manque, parents compris.
pub fn private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    set_mode(path, 0o700)
}

/// Copie `src` (fichier ou dossier deja resolu dans le depot, jamais un
/// lien symbolique) vers `dst`, qui ne doit pas exister.
pub fn copy(src: &Path, dst: &Path, budget: &mut Budget) -> Result<Copied, String> {
    let mut copied = Copied::default();
    let meta = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if meta.is_file() {
        copy_file(src, dst, budget, &mut copied)?;
    } else if meta.is_dir() {
        copy_dir(src, dst, budget, &mut copied, 0)?;
    } else {
        return Err("ni fichier ni dossier".into());
    }
    Ok(copied)
}

fn copy_dir(
    src: &Path,
    dst: &Path,
    budget: &mut Budget,
    copied: &mut Copied,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!(
            "plus de {MAX_DEPTH} niveaux de dossiers : montez un dossier moins profond"
        ));
    }
    budget.entry()?;
    std::fs::create_dir(dst).map_err(|e| e.to_string())?;
    set_mode(dst, 0o755).map_err(|e| e.to_string())?;
    // Lu en flux : chaque entree, ignoree ou non, compte dans le budget
    // (un dossier de millions d'entrees n'est jamais charge en entier).
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        // Type de l'entree elle-meme : un lien symbolique n'est jamais suivi.
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        let target = dst.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &target, budget, copied, depth + 1)?;
        } else if kind.is_file() {
            copy_file(&entry.path(), &target, budget, copied)?;
        } else {
            budget.entry()?;
            copied.skipped += 1;
        }
    }
    Ok(())
}

/// Ouvre `src` en lecture sans suivre de lien symbolique (`O_NOFOLLOW` :
/// un lien pose a sa place entre le parcours et l'ouverture est refuse) ni
/// attendre (`O_NONBLOCK` : un tube pose a sa place ne bloque pas).
#[cfg(unix)]
fn open_nofollow(src: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(src)
}

#[cfg(not(unix))]
fn open_nofollow(src: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(src)
}

fn copy_file(
    src: &Path,
    dst: &Path,
    budget: &mut Budget,
    copied: &mut Copied,
) -> Result<(), String> {
    budget.entry()?;
    let too_big = || {
        format!(
            "plus de {} Mio a copier : montez moins de fichiers",
            MAX_BYTES >> 20
        )
    };
    let meta = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        copied.skipped += 1;
        return Ok(());
    }
    let input = open_nofollow(src).map_err(|e| e.to_string())?;
    // Type et taille du fichier ouvert lui-meme.
    let meta = input.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        copied.skipped += 1;
        return Ok(());
    }
    if meta.len() > budget.bytes {
        return Err(too_big());
    }
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| e.to_string())?;
    // Un octet de plus que le budget : un fichier qui grandit est vu.
    let mut limited = input.take(budget.bytes + 1);
    let n = std::io::copy(&mut limited, &mut output).map_err(|e| e.to_string())?;
    if n > budget.bytes {
        return Err(too_big());
    }
    output.flush().map_err(|e| e.to_string())?;
    drop(output);
    set_mode(dst, 0o644).map_err(|e| e.to_string())?;
    budget.bytes -= n;
    copied.files += 1;
    copied.bytes += n;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_are_canonical() {
        assert_eq!(parse_marker(&marker(0)), Some(0));
        assert_eq!(parse_marker(&marker(12)), Some(12));
        for bad in [
            "ciphera-files/",
            "ciphera-files/01",
            "ciphera-files/1/..",
            "ciphera-files/-1",
            "ciphera-files/4096",
            "/etc",
            "./ciphera-files/1",
            "ciphera-files/1 ",
        ] {
            assert_eq!(parse_marker(bad), None, "{bad}");
        }
    }
}
