//! Chaine de jonction d'un serveur distant (ADR 0004), commune au plan de
//! controle (qui la produit) et a l'agent (`ciphera-agent join`, qui la lit).
//!
//! Format : `cj1_` + base64url sans remplissage de `url\npin\ntoken` :
//! - `url` : acces direct du panneau, `https://<IP>:<port>` sous la forme
//!   exacte de `SocketAddr::to_string` ;
//! - `pin` : SHA-256 (hexadecimal minuscule) de la cle publique (SPKI DER)
//!   du certificat du panneau (`tls/panel.crt`) ;
//! - `token` : jeton `cj_` + 32 octets en base64 URL.
//!
//! Les durees de vie du jeton ([`JOIN_TOKEN_TTL`], [`ENROLL_GRACE`]) sont
//! ici pour que l'agent borne son attente avec les memes valeurs que le
//! panneau.

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use zeroize::Zeroizing;

/// Duree de validite d'un jeton de jonction (decision du 2026-12-03).
pub const JOIN_TOKEN_TTL: Duration = Duration::from_secs(3600);
/// Delai, apres l'expiration, pendant lequel un jeton deja utilise peut
/// encore aboutir et son certificat etre rendu (seule source de ces 10
/// minutes : signataire, enrolement, etat, purge, attente de l'agent).
pub const ENROLL_GRACE: Duration = Duration::from_secs(600);
/// Prefixe des jetons de jonction (suivi de 32 octets en base64 URL).
pub const JOIN_TOKEN_PREFIX: &str = "cj_";
/// Prefixe des chaines de jonction (version 1 du format).
pub const JOIN_STRING_PREFIX: &str = "cj1_";
/// Longueur maximale d'une chaine de jonction (largement au-dessus d'une
/// chaine valide : environ 200 caracteres en IPv6).
pub const MAX_JOIN_STRING_LEN: usize = 512;
/// Octets aleatoires d'un jeton.
pub const TOKEN_BYTES: usize = 32;
/// Caracteres base64 URL sans remplissage de [`TOKEN_BYTES`] octets.
pub const TOKEN_B64_LEN: usize = 43;
/// Longueur d'une epingle : SHA-256 en hexadecimal.
pub const PIN_LEN: usize = 64;

/// Chaine de jonction : `cj1_` + base64url(`url\npin\ntoken`).
pub fn join_string(panel_url: &str, pin_sha256_hex: &str, token: &str) -> String {
    let inner = Zeroizing::new(format!("{panel_url}\n{pin_sha256_hex}\n{token}"));
    format!(
        "{JOIN_STRING_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(inner.as_bytes())
    )
}

/// Lit une chaine de jonction ; `None` si elle n'est pas exactement de la
/// forme produite par [`join_string`] : prefixe `cj1_`, base64 URL sans
/// remplissage, trois lignes separees par `\n`, URL `https://<IP>:<port>`
/// sous forme canonique (IP litterale, port non nul, ni chemin, ni nom,
/// ni zone), epingle de 64 caracteres hexadecimaux minuscules, jeton
/// `cj_` + 43 caracteres base64 URL. Longueur bornee ; aucune panique.
pub fn parse_join_string(s: &str) -> Option<(String, String, String)> {
    if s.len() > MAX_JOIN_STRING_LEN {
        return None;
    }
    let encoded = s.strip_prefix(JOIN_STRING_PREFIX)?;
    let decoded = Zeroizing::new(URL_SAFE_NO_PAD.decode(encoded).ok()?);
    let text = std::str::from_utf8(&decoded).ok()?;
    let mut lines = text.split('\n');
    let (url, pin, token) = (lines.next()?, lines.next()?, lines.next()?);
    if lines.next().is_some() {
        return None;
    }
    if !(valid_panel_url(url) && valid_pin(pin) && valid_token(token)) {
        return None;
    }
    Some((url.to_string(), pin.to_string(), token.to_string()))
}

/// `https://` + `ip:port` (ou `[ipv6]:port`) sous la forme exacte de
/// `SocketAddr::to_string`, port non nul, IP specifiee.
pub fn valid_panel_url(url: &str) -> bool {
    let Some(authority) = url.strip_prefix("https://") else {
        return false;
    };
    match authority.parse::<SocketAddr>() {
        Ok(addr) => {
            addr.port() != 0 && !addr.ip().is_unspecified() && addr.to_string() == authority
        }
        Err(_) => false,
    }
}

/// Epingle : [`PIN_LEN`] caracteres hexadecimaux minuscules.
pub fn valid_pin(pin: &str) -> bool {
    pin.len() == PIN_LEN && pin.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Jeton : `cj_` + [`TOKEN_B64_LEN`] caracteres base64 URL de
/// [`TOKEN_BYTES`] octets.
pub fn valid_token(token: &str) -> bool {
    let Some(body) = token.strip_prefix(JOIN_TOKEN_PREFIX) else {
        return false;
    };
    body.len() == TOKEN_B64_LEN
        && URL_SAFE_NO_PAD
            .decode(body)
            .is_ok_and(|b| b.len() == TOKEN_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn token() -> String {
        format!("{JOIN_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode([7u8; 32]))
    }

    #[test]
    fn roundtrip_and_canonical_forms() {
        let t = token();
        let s = join_string("https://203.0.113.7:8443", PIN, &t);
        assert!(s.starts_with(JOIN_STRING_PREFIX));
        assert_eq!(
            parse_join_string(&s),
            Some(("https://203.0.113.7:8443".into(), PIN.into(), t.clone()))
        );
        for bad_url in [
            "http://203.0.113.7:8443",
            "https://203.0.113.7",
            "https://203.0.113.7:0",
            "https://0.0.0.0:8443",
            "https://panel.example:8443",
            "https://203.0.113.7:8443/",
        ] {
            assert_eq!(parse_join_string(&join_string(bad_url, PIN, &t)), None);
        }
        assert_eq!(
            parse_join_string(&join_string(
                "https://203.0.113.7:8443",
                &PIN.to_uppercase(),
                &t
            )),
            None,
            "epingle en minuscules seulement"
        );
        assert_eq!(parse_join_string(&"cj1_A".repeat(200)), None);
    }

    #[test]
    fn lifetimes_are_one_hour_and_ten_minutes() {
        assert_eq!(JOIN_TOKEN_TTL, Duration::from_secs(3600));
        assert_eq!(ENROLL_GRACE, Duration::from_secs(600));
    }
}
