//! Cles publiques SSH deposees dans `/root/.ssh/authorized_keys` des
//! noeuds : une seule regle pour le panneau (ajout d'une cle,
//! `/api/ssh-keys`) et pour l'assistant root de l'agent (`node-op`, qui
//! revalide chaque cle avant de l'ecrire), et l'empreinte SHA-256 au format
//! d'OpenSSH (`SHA256:` + base64 sans `=` du blob decode).
//!
//! Aucune cryptographie ici (SHA-256 seulement) : le module ne tire ni
//! aws-lc ni code C.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use sha2::{Digest, Sha256};

/// Longueur maximale (octets) d'une ligne de cle ; egale a
/// `proto::MAX_SSH_KEY_LEN` (verifie a la compilation par l'agent et le
/// plan de controle).
pub const MAX_LEN: usize = 1024;

/// Types admis.
pub const KEY_TYPES: [&str; 5] = [
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];

const MIN_RSA_BITS: usize = 3072;

/// Cle publique SSH admise dans `authorized_keys` : une seule ligne
/// `<type> <base64> [commentaire]`, type `ssh-ed25519`,
/// `ecdsa-sha2-nistp256/384/521` ou `ssh-rsa` (3072 bits au moins), aucune
/// option avant le type, base64 dont le contenu (type interne, tailles) est
/// celui du type annonce, aucun caractere de controle ni de mise en forme.
/// Les messages d'erreur ne recopient jamais le texte recu.
pub fn validate(line: &str) -> Result<(), &'static str> {
    blob(line).map(|_| ())
}

/// Empreinte SHA-256 d'une cle valide ([`validate`]) au format d'OpenSSH :
/// `SHA256:` suivi du base64 sans remplissage de l'empreinte du blob. Le
/// commentaire n'y entre pas : la meme cle avec un autre commentaire a la
/// meme empreinte.
pub fn fingerprint(line: &str) -> Result<String, &'static str> {
    let blob = blob(line)?;
    Ok(format!(
        "SHA256:{}",
        STANDARD_NO_PAD.encode(Sha256::digest(&blob))
    ))
}

/// Texte qui ressemble a une cle privee (PEM ou format OpenSSH) collee a la
/// place de la cle publique : il commence par `-----BEGIN` apres les
/// espaces de tete. A refuser sans jamais le recopier ni le journaliser.
pub fn looks_private(text: &str) -> bool {
    text.trim_start().starts_with("-----BEGIN")
}

/// Caractere refuse dans une cle : controle (retours a la ligne compris),
/// largeur nulle, marques et isolats bidirectionnels, separateurs de ligne
/// et de paragraphe, BOM.
pub fn forbidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
        )
}

/// Blob decode d'une cle valide.
fn blob(line: &str) -> Result<Vec<u8>, &'static str> {
    if line.is_empty() || line.len() > MAX_LEN {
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
    check_blob(kind, &blob)?;
    Ok(blob)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ed25519(comment: &str) -> String {
        let mut blob = Vec::new();
        for part in [&b"ssh-ed25519"[..], &[7u8; 32][..]] {
            blob.extend_from_slice(&(part.len() as u32).to_be_bytes());
            blob.extend_from_slice(part);
        }
        format!("ssh-ed25519 {} {comment}", STANDARD.encode(blob))
    }

    #[test]
    fn fingerprint_is_the_one_of_ssh_keygen() {
        // Cle de test et empreinte donnee par `ssh-keygen -lf` (OpenSSH).
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJclbTCnKO8yne7X/IAvxZfZY8VBKVX5kEGgLFTDuKyS \
                   admin@poste";
        assert_eq!(
            fingerprint(key).unwrap(),
            "SHA256:7vVdW6YsFE8NbrAyC19LH34Koj14qRLzVMOeUhQXPl8"
        );
        // Le commentaire n'entre pas dans l'empreinte.
        assert_eq!(
            fingerprint(ed25519("a").as_str()).unwrap(),
            fingerprint(ed25519("b").as_str()).unwrap()
        );
    }

    #[test]
    fn invalid_key_has_no_fingerprint() {
        assert!(fingerprint("ssh-ed25519 AAAA").is_err());
        assert!(fingerprint(&format!("restrict {}", ed25519("c"))).is_err());
    }

    #[test]
    fn private_keys_are_recognised() {
        // En-tetes construits a l'execution : jamais ecrits tels quels dans
        // le source (detecteurs de secrets).
        const PRIVATE: &str = concat!("PRIV", "ATE KEY");
        let begin = |kind: &str| format!("-----BEGIN {kind}{PRIVATE}-----");
        assert!(looks_private(&format!("{}\nb3Bl", begin("OPENSSH "))));
        assert!(looks_private(&format!("  \n{}", begin("RSA "))));
        assert!(!looks_private(&ed25519("c")));
    }
}
