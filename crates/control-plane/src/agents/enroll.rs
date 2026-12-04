//! Jetons de jonction des serveurs distants (ADR 0004).
//!
//! Le proprietaire cree un jeton `cj_` + 32 octets du generateur du systeme
//! (base64 URL), valable [`JOIN_TOKEN_TTL`], a usage unique. La base n'en
//! garde que le SHA-256 (`session::hash_token`) ; le jeton n'apparait dans
//! aucun journal, aucune ligne d'audit, aucune erreur. L'identifiant du
//! futur serveur (`server_id`) est tire a la creation.
//!
//! Le jeton voyage dans une chaine de jonction opaque, `cj1_` +
//! base64url(`url\npin\ntoken`) :
//! - `url` : acces direct du panneau, `https://<IP publique>:<port du
//!   panneau>` (le domaine du panneau, servi par le proxy avec un certificat
//!   ACME, ne convient pas a l'epinglage) ;
//! - `pin` : SHA-256 (hexadecimal minuscule) de la cle publique (SPKI DER)
//!   de `tls/panel.crt`, stable au renouvellement du certificat ;
//! - `token` : le jeton.
//!
//! Lien agent et IP annoncee ([`check_link`]) : l'agent distant visera l'IP
//! publique de l'instance (`Config::public_ip`) sur le port du lien. La
//! creation est refusee si le lien est en boucle locale, si l'IP publique
//! est inconnue, ou si l'adresse d'ecoute du lien ne couvre pas la famille
//! de cette IP : `0.0.0.0` et une IPv4 precise ne couvrent que l'IPv4, une
//! IPv6 precise que l'IPv6. `::` est accepte pour les deux familles : sous
//! Linux, une socket sur `::` recoit aussi l'IPv4 en double pile
//! (`net.ipv6.bindv6only = 0`, le defaut) ; un hote regle en IPv6 seule
//! (`bindv6only = 1`) ne serait pas joignable en IPv4, ce que le panneau ne
//! peut pas savoir d'ici (a ecrire dans le guide d'exploitation des
//! serveurs, tache 17 du plan). Une adresse
//! precise de la bonne famille est acceptee meme si elle differe de l'IP
//! publique : derriere un NAT, le lien ecoute l'IP privee.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::TryRng;
use rand::rngs::SysRng;
use sha2::{Digest, Sha256};
use shared::config::Config;
use shared::ids::ServerId;
use sqlx::PgConnection;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::auth::session::hash_token;

/// Duree de validite d'un jeton de jonction (decision du 2026-12-03).
pub const JOIN_TOKEN_TTL: Duration = Duration::from_secs(3600);
/// Prefixe des jetons de jonction (suivi de 32 octets en base64 URL).
pub const JOIN_TOKEN_PREFIX: &str = "cj_";
/// Prefixe des chaines de jonction (version 1 du format).
pub const JOIN_STRING_PREFIX: &str = "cj1_";
/// Jetons non utilises et non expires au plus.
pub const MAX_PENDING_JOIN_TOKENS: i64 = 10;
/// Delai, apres l'expiration, pendant lequel un jeton deja utilise peut
/// encore aboutir (meme borne que le signataire).
pub const ENROLL_GRACE: Duration = Duration::from_secs(600);
/// Un jeton expire depuis plus longtemps est supprime.
pub const PURGE_AFTER: Duration = Duration::from_secs(24 * 3600);
/// Longueur maximale d'un nom de serveur.
pub const MAX_SERVER_NAME_CHARS: usize = 64;
/// Nom reserve au serveur du plan de controle.
pub const RESERVED_SERVER_NAME: &str = "local";
/// Origine de l'installeur par defaut (`<origine>/install.sh`) ; une
/// origine de releases choisie par l'operateur (`CIPHERA_RELEASE_BASE_URL`)
/// la remplace si elle est en HTTPS.
pub const DEFAULT_INSTALLER_ORIGIN: &str = Config::DEFAULT_RELEASE_BASE_URL;
/// Longueur maximale d'une chaine de jonction (largement au-dessus d'une
/// chaine valide : environ 200 caracteres en IPv6).
pub const MAX_JOIN_STRING_LEN: usize = 512;

/// Octets aleatoires d'un jeton.
const TOKEN_BYTES: usize = 32;
/// Caracteres base64 URL sans remplissage de 32 octets.
const TOKEN_B64_LEN: usize = 43;
/// Longueur d'une epingle : SHA-256 en hexadecimal.
const PIN_LEN: usize = 64;

/// Nouveau jeton `cj_` + 32 octets aleatoires (43 caracteres base64 URL).
pub fn generate() -> Result<Zeroizing<String>, rand::rngs::SysError> {
    let mut bytes = Zeroizing::new([0u8; TOKEN_BYTES]);
    SysRng.try_fill_bytes(bytes.as_mut())?;
    Ok(Zeroizing::new(format!(
        "{JOIN_TOKEN_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(bytes.as_ref())
    )))
}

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
/// `SocketAddr::to_string`, port non nul.
fn valid_panel_url(url: &str) -> bool {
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

fn valid_pin(pin: &str) -> bool {
    pin.len() == PIN_LEN && pin.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_token(token: &str) -> bool {
    let Some(body) = token.strip_prefix(JOIN_TOKEN_PREFIX) else {
        return false;
    };
    body.len() == TOKEN_B64_LEN
        && URL_SAFE_NO_PAD
            .decode(body)
            .is_ok_and(|b| b.len() == TOKEN_BYTES)
}

/// URL d'acces direct du panneau : `https://<ip>:<port>` (`[ipv6]:port`).
pub fn panel_url(ip: IpAddr, port: u16) -> String {
    format!("https://{}", SocketAddr::new(ip, port))
}

/// Epingle du panneau : SHA-256 (hexadecimal minuscule) de la cle publique
/// (SPKI DER) de `<config_dir>/tls/panel.crt`.
pub fn panel_pin(config_dir: &Path) -> io::Result<String> {
    let pem = std::fs::read_to_string(config_dir.join("tls").join("panel.crt"))?;
    let spki = pki::der_from_pem(&pem)
        .and_then(|der| pki::public_key_der(&der))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "certificat du panneau illisible",
            )
        })?;
    Ok(Sha256::digest(&spki)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Commande a lancer sur le serveur a ajouter.
pub fn install_command(release_base_url: &str, join: &str) -> String {
    let origin = if release_base_url.starts_with("https://") {
        release_base_url.trim_end_matches('/')
    } else {
        DEFAULT_INSTALLER_ORIGIN
    };
    format!("curl -fsSL {origin}/install.sh | sudo sh -s -- --join {join}")
}

/// Nom de serveur refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    /// Vide, trop long ou hors de `[A-Za-z0-9._-]`.
    Invalid,
    /// `local` (sans tenir compte de la casse).
    Reserved,
}

/// Nom de serveur : espaces de bord retires, 1 a 64 caracteres parmi les
/// lettres ASCII, chiffres, `-`, `_` et `.` ; `local` reserve.
pub fn clean_server_name(raw: &str) -> Result<String, NameError> {
    let name = raw.trim();
    if name.is_empty()
        || name.len() > MAX_SERVER_NAME_CHARS
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(NameError::Invalid);
    }
    if name.eq_ignore_ascii_case(RESERVED_SERVER_NAME) {
        return Err(NameError::Reserved);
    }
    Ok(name.to_string())
}

/// Raison pour laquelle aucun agent distant ne pourrait joindre le lien.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRefusal {
    /// `CIPHERA_AGENT_LINK_BIND` est une boucle locale.
    Loopback,
    /// Aucune IP publique connue (`Config::public_ip`).
    PublicIpUnknown,
    /// Le lien n'ecoute pas la famille de l'IP publique.
    FamilyMismatch,
}

/// IP publique annoncee aux agents distants (voir l'en-tete du module).
pub fn check_link(cfg: &Config) -> Result<IpAddr, LinkRefusal> {
    if !cfg.agent_link_is_public() {
        return Err(LinkRefusal::Loopback);
    }
    let ip = cfg.public_ip.ok_or(LinkRefusal::PublicIpUnknown)?;
    let bind = cfg.agent_link_bind;
    let covered = match bind {
        IpAddr::V6(v6) if v6.is_unspecified() => true,
        _ => bind.is_ipv4() == ip.is_ipv4(),
    };
    if covered {
        Ok(ip)
    } else {
        Err(LinkRefusal::FamilyMismatch)
    }
}

/// Verrou des creations de jetons (compte des jetons en attente et unicite
/// des noms), jusqu'a la fin de la transaction.
pub async fn lock(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('ciphera.join_tokens'))")
        .execute(conn)
        .await?;
    Ok(())
}

/// Supprime les jetons expires depuis plus de [`PURGE_AFTER`] et vide le
/// certificat des jetons expires (il n'est plus rendu).
pub async fn purge(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM join_tokens WHERE expires_at < now() - make_interval(secs => $1)")
        .bind(PURGE_AFTER.as_secs_f64())
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "UPDATE join_tokens SET cert_pem = NULL WHERE cert_pem IS NOT NULL AND expires_at <= now()",
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Jetons non utilises et non expires.
pub async fn pending_count(conn: &mut PgConnection) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM join_tokens WHERE used_at IS NULL AND expires_at > now()",
    )
    .fetch_one(conn)
    .await
}

/// Vrai si `name` (sans tenir compte de la casse) est celui d'un serveur
/// distant non revoque, ou d'un jeton qui peut encore aboutir : non utilise
/// et non expire, ou utilise sans certificat dans le delai de grace.
pub async fn name_taken(conn: &mut PgConnection, name: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM servers \
                        WHERE kind = 'remote' AND revoked_at IS NULL AND lower(name) = lower($1)) \
             OR EXISTS (SELECT 1 FROM join_tokens \
                        WHERE lower(server_name) = lower($1) AND issued_at IS NULL \
                          AND (expires_at > now() \
                               OR (used_at IS NOT NULL \
                                   AND expires_at > now() - make_interval(secs => $2))))",
    )
    .bind(name)
    .bind(ENROLL_GRACE.as_secs_f64())
    .fetch_one(conn)
    .await
}

const TS: &str = "'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'";

/// Jeton cree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inserted {
    pub id: Uuid,
    pub server_id: ServerId,
    /// RFC 3339 (UTC).
    pub expires_at: String,
}

/// Enregistre le hache de `token` pour le serveur `name` (nouvel
/// identifiant de serveur), valable [`JOIN_TOKEN_TTL`].
pub async fn insert(
    conn: &mut PgConnection,
    name: &str,
    token: &str,
    created_by: Uuid,
) -> sqlx::Result<Inserted> {
    let id = Uuid::new_v4();
    let server_id = ServerId::new();
    let expires_at: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "INSERT INTO join_tokens (id, token_hash, server_name, created_by, expires_at, server_id) \
         VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5), $6) \
         RETURNING to_char(expires_at AT TIME ZONE 'UTC', {TS})"
    )))
    .bind(id)
    .bind(hash_token(token))
    .bind(name)
    .bind(created_by)
    .bind(JOIN_TOKEN_TTL.as_secs_f64())
    .bind(server_id.0)
    .fetch_one(conn)
    .await?;
    Ok(Inserted {
        id,
        server_id,
        expires_at,
    })
}

/// Etat d'un jeton (voir `api_types::servers::JoinTokenState`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// `pending`, `connecting`, `ready` ou `expired`.
    pub state: String,
    pub server_id: Uuid,
    /// RFC 3339 (UTC).
    pub expires_at: String,
}

/// Etat du jeton `id` ; `None` s'il n'existe pas (ou a ete purge).
pub async fn status(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<Status>> {
    let row: Option<(String, Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT CASE \
                  WHEN EXISTS (SELECT 1 FROM servers s WHERE s.id = t.server_id) THEN 'ready' \
                  WHEN t.used_at IS NULL AND t.expires_at > now() THEN 'pending' \
                  WHEN t.used_at IS NOT NULL \
                       AND t.expires_at > now() - make_interval(secs => $2) THEN 'connecting' \
                  ELSE 'expired' END, \
                t.server_id, \
                to_char(t.expires_at AT TIME ZONE 'UTC', {TS}) \
         FROM join_tokens t WHERE t.id = $1"
    )))
    .bind(id)
    .bind(ENROLL_GRACE.as_secs_f64())
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(state, server_id, expires_at)| Status {
        state,
        server_id,
        expires_at,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_prefixed_random_and_long() {
        let a = generate().unwrap();
        let b = generate().unwrap();
        assert!(a.starts_with(JOIN_TOKEN_PREFIX));
        assert_eq!(a.len(), JOIN_TOKEN_PREFIX.len() + TOKEN_B64_LEN);
        assert!(valid_token(&a));
        assert_ne!(*a, *b);
    }

    #[test]
    fn server_names() {
        assert_eq!(clean_server_name(" web-1.eu_2 "), Ok("web-1.eu_2".into()));
        assert_eq!(clean_server_name(&"a".repeat(64)), Ok("a".repeat(64)));
        for bad in ["", "  ", "a b", "é", "a/b", "a\tb", &"a".repeat(65)] {
            assert_eq!(clean_server_name(bad), Err(NameError::Invalid), "{bad:?}");
        }
        for reserved in ["local", "LOCAL", " Local "] {
            assert_eq!(clean_server_name(reserved), Err(NameError::Reserved));
        }
    }

    fn cfg(bind: &str, ip: Option<&str>) -> Config {
        let mut c = Config::from_lookup(|name| match name {
            "CIPHERA_DATABASE_URL" => Some("postgres://u:p@127.0.0.1/c".into()),
            _ => None,
        })
        .unwrap();
        c.agent_link_bind = bind.parse().unwrap();
        c.public_ip = ip.map(|i| i.parse().unwrap());
        c
    }

    #[test]
    fn link_checks() {
        use LinkRefusal::*;
        let v4 = "203.0.113.7";
        let v6 = "2001:db8::7";
        for (bind, ip, expected) in [
            ("127.0.0.1", Some(v4), Err(Loopback)),
            ("::1", Some(v6), Err(Loopback)),
            ("0.0.0.0", None, Err(PublicIpUnknown)),
            ("0.0.0.0", Some(v4), Ok(())),
            ("0.0.0.0", Some(v6), Err(FamilyMismatch)),
            ("::", Some(v4), Ok(())),
            ("::", Some(v6), Ok(())),
            ("10.0.0.2", Some(v4), Ok(())),
            ("10.0.0.2", Some(v6), Err(FamilyMismatch)),
            ("2001:db8::1", Some(v6), Ok(())),
            ("2001:db8::1", Some(v4), Err(FamilyMismatch)),
        ] {
            let got = check_link(&cfg(bind, ip)).map(|_| ());
            assert_eq!(got, expected, "{bind} / {ip:?}");
        }
    }

    #[test]
    fn command_uses_an_https_installer_origin() {
        assert_eq!(
            install_command("https://get.ciphera.ch", "cj1_x"),
            "curl -fsSL https://get.ciphera.ch/install.sh | sudo sh -s -- --join cj1_x"
        );
        assert_eq!(
            install_command("https://mirror.example/", "cj1_x"),
            "curl -fsSL https://mirror.example/install.sh | sudo sh -s -- --join cj1_x"
        );
        // Jamais `curl http://… | sudo sh`.
        assert!(install_command("http://127.0.0.1:9", "cj1_x").contains("https://get.ciphera.ch/"));
    }

    #[test]
    fn panel_urls_are_canonical() {
        let v6 = panel_url("2001:db8::7".parse().unwrap(), 8443);
        assert_eq!(v6, "https://[2001:db8::7]:8443");
        assert!(valid_panel_url(&v6));
        assert!(valid_panel_url(&panel_url(
            "203.0.113.7".parse().unwrap(),
            1
        )));
        assert!(!valid_panel_url("https://0.0.0.0:8443"));
    }
}
