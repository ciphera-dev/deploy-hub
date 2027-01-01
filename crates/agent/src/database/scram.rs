//! Verificateur SCRAM-SHA-256 de PostgreSQL (RFC 5802, RFC 7677), calcule
//! par l'agent : l'instruction qui cree ou modifie un compte ne porte jamais
//! le mot de passe en clair, seulement `SCRAM-SHA-256$<iterations>:<sel>$
//! <StoredKey>:<ServerKey>` (format de `pg_authid.rolpassword`).
//!
//! PBKDF2-HMAC-SHA256 et HMAC par aws-lc-rs (meme bibliotheque que le
//! fournisseur TLS), SHA-256 par `sha2`, sel tire de `aws_lc_rs::rand`.

use std::num::NonZeroU32;

use aws_lc_rs::rand::{self, SystemRandom};
use aws_lc_rs::{hmac, pbkdf2};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Iterations de PBKDF2 (valeur par defaut de PostgreSQL).
pub const ITERATIONS: u32 = 4096;
/// Longueur du sel (PostgreSQL : 16 octets).
pub const SALT_LEN: usize = 16;

/// Verificateur `SCRAM-SHA-256$<iterations>:<sel>$<StoredKey>:<ServerKey>`
/// (base64 standard) du mot de passe `password` (deja conforme a
/// `shared::databases::valid_password` : ASCII alphanumerique, donc
/// SASLprep sans effet). `iterations` nul : 1.
pub fn scram_sha256_verifier(
    password: &str,
    salt: &[u8; SALT_LEN],
    iterations: u32,
) -> Zeroizing<String> {
    let rounds = NonZeroU32::new(iterations).unwrap_or(NonZeroU32::MIN);
    let mut salted = Zeroizing::new([0u8; 32]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        rounds,
        salt,
        password.as_bytes(),
        salted.as_mut(),
    );
    let key = hmac::Key::new(hmac::HMAC_SHA256, salted.as_ref());
    let client_key = Zeroizing::new(hmac::sign(&key, b"Client Key").as_ref().to_vec());
    let stored_key = Sha256::digest(client_key.as_slice());
    let server_key = hmac::sign(&key, b"Server Key");
    let mut out = Zeroizing::new(String::with_capacity(160));
    out.push_str("SCRAM-SHA-256$");
    out.push_str(&rounds.get().to_string());
    out.push(':');
    base64(&mut out, salt);
    out.push('$');
    base64(&mut out, &stored_key);
    out.push(':');
    base64(&mut out, server_key.as_ref());
    out
}

/// Verificateur avec un sel neuf de l'aleatoire du systeme et `ITERATIONS` ;
/// `None` si cet aleatoire est indisponible.
pub fn new_verifier(password: &str) -> Option<Zeroizing<String>> {
    let salt: [u8; SALT_LEN] = rand::generate(&SystemRandom::new()).ok()?.expose();
    Some(scram_sha256_verifier(password, &salt, ITERATIONS))
}

/// Base64 standard (RFC 4648, avec `=`), ajoute a `out`.
fn base64(out: &mut String, bytes: &[u8]) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let sym = |shift: u32| char::from(ALPHABET[((n >> shift) & 63) as usize]);
        out.push(sym(18));
        out.push(sym(12));
        out.push(if chunk.len() > 1 { sym(6) } else { '=' });
        out.push(if chunk.len() > 2 { sym(0) } else { '=' });
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    use super::*;

    #[test]
    fn base64_matches_the_reference() {
        for len in 0..40 {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let mut ours = String::new();
            base64(&mut ours, &bytes);
            assert_eq!(ours, STANDARD.encode(&bytes), "longueur {len}");
        }
    }

    /// Echange de la RFC 7677 (section 3) : le verificateur suffit a
    /// verifier la preuve du client et a produire la signature du serveur.
    #[test]
    fn scram_verifier_matches_rfc7677_vector() {
        // Mot de passe de l'exemple de la RFC, assemble a l'execution.
        let password = ["pen", "cil"].concat();
        let salt: [u8; 16] = STANDARD
            .decode("W22ZaJ0SNY7soEsUEjb6gQ==")
            .unwrap()
            .try_into()
            .unwrap();
        let verifier = scram_sha256_verifier(&password, &salt, 4096);
        let rest = verifier.strip_prefix("SCRAM-SHA-256$4096:").unwrap();
        let (salt_b64, keys) = rest.split_once('$').unwrap();
        assert_eq!(salt_b64, "W22ZaJ0SNY7soEsUEjb6gQ==");
        let (stored, server) = keys.split_once(':').unwrap();
        let stored = STANDARD.decode(stored).unwrap();
        let server = STANDARD.decode(server).unwrap();

        let nonce = "rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0";
        let auth = format!(
            "n=user,r=rOprNGfwEbeRWgbNEkqO,r={nonce},s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096,c=biws,r={nonce}"
        );
        let server_key = hmac::Key::new(hmac::HMAC_SHA256, &server);
        let signature = hmac::sign(&server_key, auth.as_bytes());
        assert_eq!(
            STANDARD.encode(signature.as_ref()),
            "6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="
        );
        let proof = STANDARD
            .decode("dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=")
            .unwrap();
        let stored_key = hmac::Key::new(hmac::HMAC_SHA256, &stored);
        let client_signature = hmac::sign(&stored_key, auth.as_bytes());
        let client_key: Vec<u8> = proof
            .iter()
            .zip(client_signature.as_ref())
            .map(|(a, b)| a ^ b)
            .collect();
        assert_eq!(Sha256::digest(&client_key).as_slice(), stored.as_slice());
    }

    #[test]
    fn verifier_never_contains_the_password() {
        let password = "Ab1".repeat(12);
        let a = new_verifier(&password).unwrap();
        let b = new_verifier(&password).unwrap();
        assert!(!a.contains(&password));
        // Sel neuf a chaque fois.
        assert_ne!(a.as_str(), b.as_str());
        assert!(a.starts_with("SCRAM-SHA-256$4096:"));
    }
}
