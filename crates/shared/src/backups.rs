//! Catalogue des sauvegardes, commun au protocole, a l'agent et au plan de
//! controle : frequences, fournisseurs, sortes de jeux, limites, manifeste
//! `cphb1` (feature `backups-manifest`, qui tire `serde_json`), cles d'objet, regles des destinations S3 et image auxiliaire
//! epinglee par digest (`deploy/backup/helper.digest`, compilee ici).
//!
//! Format `cphb1` : le clair compresse (zstd) commence par une ligne JSON de
//! manifeste ([`Manifest::to_line`]), puis la charge (dump ou archive). Une
//! restauration manuelle reste possible : `age -d | zstd -d | tail -n +2`.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::databases::Engine;
use crate::ids::ServerId;
use crate::net;

#[cfg(feature = "backups-manifest")]
mod manifest;
#[cfg(feature = "backups-manifest")]
pub use manifest::{Manifest, ManifestError, ManifestSource};

/// Frequence d'une planification : toutes les 6 h, chaque jour, chaque
/// lundi.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Frequency {
    #[serde(rename = "6h")]
    Every6h,
    #[serde(rename = "daily")]
    Daily,
    #[serde(rename = "weekly")]
    Weekly,
}

impl Frequency {
    pub const ALL: [Frequency; 3] = [Frequency::Every6h, Frequency::Daily, Frequency::Weekly];

    /// Valeur de la colonne `backup_schedules.frequency` et de l'API.
    pub fn as_str(self) -> &'static str {
        match self {
            Frequency::Every6h => "6h",
            Frequency::Daily => "daily",
            Frequency::Weekly => "weekly",
        }
    }

    /// Inverse exact de [`Frequency::as_str`].
    pub fn parse(s: &str) -> Option<Frequency> {
        Frequency::ALL.into_iter().find(|f| f.as_str() == s)
    }
}

/// Fournisseur d'une destination. Supabase est un prereglage S3 (D2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    S3,
    Supabase,
}

impl Provider {
    pub const ALL: [Provider; 2] = [Provider::S3, Provider::Supabase];

    /// Valeur de la colonne `backup_destinations.provider` et de l'API.
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::S3 => "s3",
            Provider::Supabase => "supabase",
        }
    }

    /// Inverse exact de [`Provider::as_str`].
    pub fn parse(s: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.as_str() == s)
    }
}

/// Origine d'un jeu de sauvegarde.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetKind {
    Schedule,
    Manual,
    Snapshot,
    PreRestore,
    PreDelete,
}

impl SetKind {
    pub const ALL: [SetKind; 5] = [
        SetKind::Schedule,
        SetKind::Manual,
        SetKind::Snapshot,
        SetKind::PreRestore,
        SetKind::PreDelete,
    ];

    /// Valeur de la colonne `backup_sets.kind` et de l'API.
    pub fn as_str(self) -> &'static str {
        match self {
            SetKind::Schedule => "schedule",
            SetKind::Manual => "manual",
            SetKind::Snapshot => "snapshot",
            SetKind::PreRestore => "pre_restore",
            SetKind::PreDelete => "pre_delete",
        }
    }

    /// Inverse exact de [`SetKind::as_str`].
    pub fn parse(s: &str) -> Option<SetKind> {
        SetKind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Jeu de securite (avant restauration ou suppression) : garde au moins
    /// [`SAFETY_RETENTION_DAYS`] jours (D8).
    pub fn is_safety(self) -> bool {
        matches!(self, SetKind::PreRestore | SetKind::PreDelete)
    }
}

/// Retentions proposees, en jours (D8).
pub const RETENTION_DAYS: [u16; 4] = [7, 14, 30, 90];
/// Retention par defaut.
pub const DEFAULT_RETENTION_DAYS: u16 = 7;
/// Retention minimale des jeux `pre_restore` et `pre_delete`.
pub const SAFETY_RETENTION_DAYS: u16 = 30;
/// Taille d'une partie d'un envoi multipart, gardee en memoire (D14).
pub const PART_SIZE: usize = 32 * 1024 * 1024;
/// Parties au plus par objet (environ 312 Gio ; au-dela, `TOO_LARGE`).
pub const MAX_PARTS: u16 = 10_000;
/// URL presignees de parties au plus par message.
pub const MAX_PART_URLS: usize = 16;
/// Validite d'une URL presignee d'envoi d'une partie (15 min).
pub const PART_URL_TTL_SECS: u32 = 900;
/// Validite d'une URL presignee de lecture (60 min).
pub const GET_URL_TTL_SECS: u32 = 3600;
/// Travail sans progres pendant cette duree : echec, envoi abandonne.
pub const STALL_SECS: u64 = 1800;
/// Jeux « maintenant » et snapshots au plus par heure et par serveur.
pub const MANUAL_SETS_PER_HOUR: u32 = 6;
/// Decalage maximal d'une planification, tire de l'uuid du serveur.
pub const MAX_JITTER_SECS: u64 = 900;
/// Destinataires age d'un objet : cle du serveur et cle de secours.
pub const MAX_RECIPIENTS: usize = 2;
/// Format du clair d'un objet.
pub const FORMAT: &str = "cphb1";
/// Longueur maximale de la ligne de manifeste, saut de ligne compris.
pub const MAX_MANIFEST_LEN: usize = 4096;
/// Longueur maximale d'un endpoint (colonne `backup_destinations.endpoint`).
pub const MAX_ENDPOINT_LEN: usize = 255;
/// Longueur maximale d'un prefixe de cles d'objet.
pub const MAX_PREFIX_LEN: usize = 128;
/// Volumes au plus dans le manifeste d'un objet.
pub const MAX_MANIFEST_VOLUMES: usize = 64;

/// Cle d'un objet : `<prefix>ciphera/<serveur>/<jeu>/<element>.cphb.zst.age`,
/// identifiants en 32 hexadecimaux. Le prefixe est deja valide
/// ([`valid_prefix`]) : vide ou termine par `/`.
pub fn object_key(prefix: &str, server: ServerId, set: Uuid, item: Uuid) -> String {
    format!(
        "{prefix}ciphera/{}/{}/{}.cphb.zst.age",
        server.0.simple(),
        set.simple(),
        item.simple()
    )
}

/// Endpoint S3 valide : schema, hote en minuscules (nom DNS ou adresse IP
/// litterale, sans crochets), port (443 ou 80 par defaut) et chemin sans `/`
/// final (vide ou commencant par `/`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Endpoint {
    /// Forme normalisee, sans `/` final : `https://hote[:port]/chemin`.
    pub fn to_url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        let default_port = if self.https { 443 } else { 80 };
        let mut url = format!("{scheme}://");
        if self.host.contains(':') {
            url.push('[');
            url.push_str(&self.host);
            url.push(']');
        } else {
            url.push_str(&self.host);
        }
        if self.port != default_port {
            url.push(':');
            url.push_str(&self.port.to_string());
        }
        url.push_str(&self.path);
        url
    }
}

/// Endpoint refuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndpointError {
    /// Ni `https://`, ni `http://` admis (adresses privees seulement).
    Scheme,
    /// Hote absent ou mal forme.
    Host,
    /// Adresse locale ou privee (ou `localhost`).
    Private,
    /// Identifiants, requete, fragment, port ou chemin invalides, ou trop
    /// long.
    Invalid,
}

impl fmt::Display for EndpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EndpointError::Scheme => "https obligatoire",
            EndpointError::Host => "hote invalide",
            EndpointError::Private => "adresse locale ou privee refusee",
            EndpointError::Invalid => "endpoint invalide",
        })
    }
}

impl std::error::Error for EndpointError {}

/// Lit un endpoint saisi. Aucune resolution ici : l'appelant resout le nom
/// et passe chaque adresse a [`ip_allowed`] (une seule refusee suffit).
pub fn parse_endpoint(raw: &str, allow_private: bool) -> Result<Endpoint, EndpointError> {
    let (https, rest) = if let Some(rest) = raw.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = raw.strip_prefix("http://") {
        if !allow_private {
            return Err(EndpointError::Scheme);
        }
        (false, rest)
    } else {
        return Err(EndpointError::Scheme);
    };
    if raw.len() > MAX_ENDPOINT_LEN {
        return Err(EndpointError::Invalid);
    }
    // Ni identifiants, ni requete, ni fragment, ni encodage, ni blanc.
    if rest
        .bytes()
        .any(|b| !b.is_ascii_graphic() || matches!(b, b'@' | b'?' | b'#' | b'%' | b'\\'))
    {
        return Err(if rest.is_ascii() {
            EndpointError::Invalid
        } else {
            EndpointError::Host
        });
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };

    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (literal, after) = inner.split_once(']').ok_or(EndpointError::Host)?;
        let ip: Ipv6Addr = literal.parse().map_err(|_| EndpointError::Host)?;
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':').ok_or(EndpointError::Invalid)?),
        };
        (Host::Ip(IpAddr::V6(ip)), port)
    } else {
        let (name, port) = match authority.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (authority, None),
        };
        let name = name.to_ascii_lowercase();
        match name.parse::<Ipv4Addr>() {
            Ok(ip) => (Host::Ip(IpAddr::V4(ip)), port),
            Err(_) => (Host::Name(dns_name(&name)?), port),
        }
    };

    let port = match port {
        None => {
            if https {
                443
            } else {
                80
            }
        }
        Some(p) => {
            if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(EndpointError::Invalid);
            }
            match p.parse::<u16>() {
                Ok(port) if port != 0 => port,
                _ => return Err(EndpointError::Invalid),
            }
        }
    };

    let host = match host {
        Host::Ip(ip) => {
            if !ip_allowed(ip, allow_private) {
                return Err(EndpointError::Private);
            }
            // `http` n'est admis que vers une adresse privee (MinIO du
            // reseau local), jamais vers une adresse publique.
            if !https && !net::is_private_ip(ip) {
                return Err(EndpointError::Scheme);
            }
            ip.to_string()
        }
        Host::Name(name) => {
            if name == "localhost" || name.ends_with(".localhost") {
                return Err(EndpointError::Private);
            }
            name
        }
    };

    let path = path.trim_end_matches('/');
    if !path.is_empty() {
        let segments_ok = path[1..].split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
        });
        if !segments_ok {
            return Err(EndpointError::Invalid);
        }
    }

    Ok(Endpoint {
        https,
        host,
        port,
        path: path.to_owned(),
    })
}

enum Host {
    Ip(IpAddr),
    Name(String),
}

/// Nom DNS en minuscules : etiquettes `[a-z0-9-]{1,63}` sans `-` au bord,
/// 253 octets au plus. La derniere etiquette n'est pas un nombre au sens du
/// WHATWG (« ends in a number ») : ni decimale, ni `0x[0-9a-f]*`. Sinon un
/// client HTTP lirait une adresse IPv4 (`127.1`, `0x7f000001`, `0x`) sans
/// passer par le resolveur, donc sans la garde des adresses.
fn dns_name(name: &str) -> Result<String, EndpointError> {
    if name.is_empty() {
        return Err(EndpointError::Host);
    }
    if name.len() > 253 {
        return Err(EndpointError::Invalid);
    }
    let labels_ok = name.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    let last_numeric = name.rsplit('.').next().is_some_and(|last| {
        last.bytes().all(|b| b.is_ascii_digit())
            || last
                .strip_prefix("0x")
                .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
    });
    if !labels_ok || last_numeric {
        return Err(EndpointError::Host);
    }
    Ok(name.to_owned())
}

/// Adresse joignable pour une sauvegarde. Bouclage, lien-local, non
/// specifiee, multicast et diffusion sont toujours refuses, y compris sous
/// forme encapsulee ; les adresses privees (table de [`net::is_private_ip`],
/// celle du SMTP) ne passent qu'avec `allow_private`
/// (`CIPHERA_BACKUP_ALLOW_PRIVATE_ENDPOINTS=1`).
///
/// Les prefixes de transition qui portent une IPv4 sont refuses en bloc, meme
/// avec `allow_private` : NAT64 local `64:ff9b:1::/48` (RFC 8215), 6to4
/// `2002::/16`, Teredo `2001::/32` et IPv4 traduite de SIIT `::ffff:0:0:0/96`
/// (RFC 2765). Aucun fournisseur S3 n'y publie son service ; les decoder
/// ajouterait des cas a tenir sans rien apporter. La table du SMTP n'est pas
/// changee.
pub fn ip_allowed(ip: IpAddr, allow_private: bool) -> bool {
    !net::is_local_ip(ip) && !is_transition(ip) && (allow_private || !net::is_private_ip(ip))
}

/// Prefixes IPv6 de transition qui portent une IPv4 et que [`net`] ne decode
/// pas : NAT64 local `64:ff9b:1::/48`, 6to4, Teredo et IPv4 traduite
/// `::ffff:0:0:0/96`. L'IPv4 mappee `::ffff:0:0/96` et le NAT64 `64:ff9b::/96`
/// ne sont pas traites ici : [`net`] les decode deja et juge l'IPv4 qu'ils
/// portent.
fn is_transition(ip: IpAddr) -> bool {
    let IpAddr::V6(v6) = ip.to_canonical() else {
        return false;
    };
    let seg = v6.segments();
    (seg[0] == 0x64 && seg[1] == 0xff9b && seg[2] == 1)
        || seg[0] == 0x2002
        || (seg[0] == 0x2001 && seg[1] == 0)
        || (seg[..4].iter().all(|s| *s == 0) && seg[4] == 0xffff && seg[5] == 0)
}

/// Endpoint S3 d'un projet Supabase : `^[a-z0-9]{20}$` →
/// `https://<ref>.supabase.co/storage/v1/s3`.
pub fn supabase_endpoint(project_ref: &str) -> Option<String> {
    (project_ref.len() == 20
        && project_ref
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
    .then(|| format!("https://{project_ref}.supabase.co/storage/v1/s3"))
}

/// Prefixes et suffixes de noms de bucket reserves par AWS.
const RESERVED_BUCKET_PREFIXES: [&str; 2] = ["xn--", "sthree-"];
const RESERVED_BUCKET_SUFFIXES: [&str; 5] =
    ["-s3alias", "--ol-s3", ".mrap", "--x-s3", "--table-s3"];

/// Nom de bucket S3 : 3 a 63 caracteres `[a-z0-9.-]`, alphanumerique au
/// debut et a la fin, ni `..`, ni `.-`, ni `-.`, ni forme d'adresse IPv4
/// (quatre nombres, zeros en tete compris), ni prefixe ou suffixe reserve
/// d'AWS.
pub fn valid_bucket(b: &str) -> bool {
    let ip_like = {
        let parts: Vec<&str> = b.split('.').collect();
        parts.len() == 4
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
    };
    let bytes = b.as_bytes();
    (3..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-'))
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && !b.contains("..")
        && !b.contains(".-")
        && !b.contains("-.")
        && b.parse::<Ipv4Addr>().is_err()
        && !ip_like
        && !RESERVED_BUCKET_PREFIXES.iter().any(|p| b.starts_with(p))
        && !RESERVED_BUCKET_SUFFIXES.iter().any(|x| b.ends_with(x))
}

/// Region : `^[a-z0-9-]{1,32}$`.
pub fn valid_region(r: &str) -> bool {
    (1..=32).contains(&r.len())
        && r.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Prefixe de cles : vide, ou segments `[a-z0-9-]{1,63}` chacun termine par
/// `/`, [`MAX_PREFIX_LEN`] octets au plus.
pub fn valid_prefix(p: &str) -> bool {
    if p.is_empty() {
        return true;
    }
    p.len() <= MAX_PREFIX_LEN
        && p.strip_suffix('/').is_some_and(|body| {
            body.split('/').all(|seg| {
                (1..=63).contains(&seg.len())
                    && seg
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
        })
}

/// Image du conteneur auxiliaire des volumes (D6), epinglee par digest.
pub fn helper_image() -> &'static str {
    HELPER_IMAGE
}

/// Ligne du fichier `.digest`, sans le saut de ligne final.
const HELPER_IMAGE: &str = include_str!("../../../deploy/backup/helper.digest").trim_ascii_end();

/// La cible (`target`) est de la meme branche que la source ou plus recente,
/// dans l'ordre de [`Engine::versions`]. Une version hors catalogue est
/// refusee.
pub fn version_at_least(engine: Engine, target: &str, source: &str) -> bool {
    // Versions du catalogue, la plus recente d'abord.
    let rank = |v: &str| engine.versions().iter().position(|e| e.version == v);
    match (rank(target), rank(source)) {
        (Some(t), Some(s)) => t <= s,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_image_is_pinned_by_digest() {
        let image = helper_image();
        let rest = image
            .strip_prefix("docker.io/library/busybox:")
            .expect("registre ou depot inattendu");
        let (tag, digest) = rest.split_once('@').expect("pas de digest");
        assert!(!tag.is_empty(), "tag vide");
        assert!(
            tag.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
            "{image} : tag flottant ou suffixe"
        );
        let hex = digest.strip_prefix("sha256:").expect("digest non sha256");
        assert_eq!(hex.len(), 64, "{image}");
        assert!(
            hex.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{image}"
        );
        assert_eq!(image, image.trim(), "blancs autour de l'image");
    }

    #[test]
    fn object_key_layout() {
        let server = ServerId(Uuid::parse_str("67e55044-10b1-426f-9247-bb680e5fe0c8").unwrap());
        let set = Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").unwrap();
        let item = Uuid::parse_str("ffeeddcc-bbaa-9988-7766-554433221100").unwrap();
        assert_eq!(
            object_key("team/", server, set, item),
            "team/ciphera/67e5504410b1426f9247bb680e5fe0c8/\
             00112233445566778899aabbccddeeff/\
             ffeeddccbbaa99887766554433221100.cphb.zst.age"
        );
        let key = object_key("", server, set, item);
        assert!(key.starts_with("ciphera/"), "{key}");
        let parts: Vec<&str> = key.split('/').collect();
        assert_eq!(parts.len(), 4);
        for part in &parts[1..3] {
            assert_eq!(part.len(), 32);
            assert!(part.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        assert!(parts[3].ends_with(".cphb.zst.age"));
    }

    #[test]
    fn endpoint_rules() {
        let scw = parse_endpoint("https://s3.fr-par.scw.cloud", false).unwrap();
        assert_eq!(
            scw,
            Endpoint {
                https: true,
                host: "s3.fr-par.scw.cloud".to_owned(),
                port: 443,
                path: String::new(),
            }
        );
        assert_eq!(scw.to_url(), "https://s3.fr-par.scw.cloud");

        let kept = parse_endpoint("https://S3.Example.com:9000/storage/v1/s3/", false).unwrap();
        assert_eq!(kept.host, "s3.example.com");
        assert_eq!(kept.port, 9000);
        assert_eq!(kept.path, "/storage/v1/s3");
        assert_eq!(kept.to_url(), "https://s3.example.com:9000/storage/v1/s3");

        assert_eq!(
            parse_endpoint("http://s3.example.com", false),
            Err(EndpointError::Scheme)
        );
        let http = parse_endpoint("http://minio.lan:9000", true).unwrap();
        assert!(!http.https);
        assert_eq!(http.port, 9000);
        assert_eq!(parse_endpoint("http://minio.lan", true).unwrap().port, 80);
        assert!(parse_endpoint("http://10.0.0.5:9000", true).is_ok());
        assert_eq!(
            parse_endpoint("http://1.1.1.1", true),
            Err(EndpointError::Scheme)
        );
        assert_eq!(
            parse_endpoint("http://[2606:4700::1111]", true),
            Err(EndpointError::Scheme)
        );
        // Un nom dont une etiquette commence par 0x reste un nom.
        assert!(parse_endpoint("https://0x1.example.com", false).is_ok());
        for scheme in [
            "ftp://s3.example.com",
            "s3.example.com",
            "HTTPS://s3.example.com",
        ] {
            assert_eq!(
                parse_endpoint(scheme, true),
                Err(EndpointError::Scheme),
                "{scheme}"
            );
        }

        assert_eq!(
            parse_endpoint("https://10.0.0.5", false),
            Err(EndpointError::Private)
        );
        assert_eq!(
            parse_endpoint("https://10.0.0.5", true).unwrap().host,
            "10.0.0.5"
        );
        assert_eq!(
            parse_endpoint("https://[::1]", false),
            Err(EndpointError::Private)
        );
        assert_eq!(
            parse_endpoint("https://[::1]:9000", true),
            Err(EndpointError::Private)
        );
        let v6 = parse_endpoint("https://[2606:4700::1111]:8443", false).unwrap();
        assert_eq!((v6.host.as_str(), v6.port), ("2606:4700::1111", 8443));
        assert_eq!(v6.to_url(), "https://[2606:4700::1111]:8443");
        for local in [
            "https://localhost",
            "https://s3.localhost",
            "https://127.0.0.1",
        ] {
            assert_eq!(
                parse_endpoint(local, true),
                Err(EndpointError::Private),
                "{local}"
            );
        }

        // Identifiants dans l'URL : assembles a l'execution, jamais un
        // litteral d'URL avec identifiants.
        let with_userinfo = ["https://", "u", ":", "p", "@", "h"].concat();
        assert_eq!(
            parse_endpoint(&with_userinfo, false),
            Err(EndpointError::Invalid)
        );
        for invalid in [
            "https://s3.example.com/?x=1",
            "https://s3.example.com/#a",
            "https://s3.example.com:0",
            "https://s3.example.com:65536",
            "https://s3.example.com:",
            "https://s3.example.com:9x",
            "https://s3.example.com/a/../b",
            "https://s3.example.com/a//b",
            "https://s3.example.com/a b",
            "https://s3.example.com/%2e%2e",
            "https://s3.example.com\\x",
        ] {
            assert_eq!(
                parse_endpoint(invalid, false),
                Err(EndpointError::Invalid),
                "{invalid}"
            );
        }
        assert_eq!(
            parse_endpoint(&format!("https://{}.example.com", "a".repeat(250)), false),
            Err(EndpointError::Invalid)
        );
        for host in [
            "https://",
            "https:///x",
            "https://-a.example.com",
            "https://a_b.example.com",
            "https://a..b",
            "https://[::1",
            "https://[zz]",
            "https://127.1",
            "https://0x7f.0.0.1",
            "https://0x7f000001",
            "https://0x7f.0x1",
            "https://0xa9fea9fe",
            "https://0x",
            "https://0X7F000001",
            "https://s3.example.0xff",
            "https://é.example.com",
        ] {
            assert!(
                matches!(
                    parse_endpoint(host, false),
                    Err(EndpointError::Host | EndpointError::Invalid)
                ),
                "{host}"
            );
        }
    }

    #[test]
    fn ip_allowed_table() {
        let never = [
            "127.0.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "255.255.255.255",
            "224.0.0.1",
            "fe80::1",
            "ff02::1",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::7f00:1",
        ];
        let private = [
            "100.64.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "240.0.0.1",
            "fd00::1",
            "10.0.0.5",
        ];
        for ip in never {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(!ip_allowed(ip, false), "{ip}");
            assert!(!ip_allowed(ip, true), "{ip} admis avec allow_private");
        }
        for ip in private {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(!ip_allowed(ip, false), "{ip}");
            assert!(ip_allowed(ip, true), "{ip} refuse avec allow_private");
        }
        for ip in [
            "64:ff9b:1::808:808",
            "64:ff9b:1::a00:1",
            "2002:0808:0808::1",
            "2002:7f00:1::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "::ffff:0:808:808",
            "::ffff:0:7f00:1",
        ] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(!ip_allowed(ip, false), "{ip}");
            assert!(!ip_allowed(ip, true), "{ip} admis avec allow_private");
        }
        for ip in [
            "1.1.1.1",
            "2606:4700::1111",
            "64:ff9b::808:808",
            "2001:db8::1",
        ] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(ip_allowed(ip, false), "{ip}");
            assert!(ip_allowed(ip, true), "{ip}");
        }
        // Tout ce que le SMTP refuse, la sauvegarde le refuse aussi.
        for ip in never.iter().chain(private.iter()) {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(net::is_private_ip(ip) || net::is_local_ip(ip), "{ip}");
        }
    }

    #[test]
    fn supabase_endpoint_from_ref() {
        let r = "abcdefghij0123456789";
        assert_eq!(
            supabase_endpoint(r).as_deref(),
            Some("https://abcdefghij0123456789.supabase.co/storage/v1/s3")
        );
        let endpoint = parse_endpoint(&supabase_endpoint(r).unwrap(), false).unwrap();
        assert_eq!(endpoint.path, "/storage/v1/s3");
        for bad in [
            "",
            "abcdefghij012345678",
            "abcdefghij01234567890",
            "ABCDEFGHIJ0123456789",
            "abcdefghij012345678.",
            "abcdefghij/123456789",
        ] {
            assert_eq!(supabase_endpoint(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn bucket_region_prefix_rules() {
        for ok in ["abc", "my-bucket", "my.bucket.2", &"a".repeat(63)] {
            assert!(valid_bucket(ok), "{ok}");
        }
        for bad in [
            "ab",
            &"a".repeat(64),
            "My-Bucket",
            "-abc",
            "abc-",
            ".abc",
            "a..b",
            "a.-b",
            "a-.b",
            "a_b",
            "192.168.1.1",
            "192.168.01.1",
            "010.0.0.1",
            "xn--abc",
            "sthree-abc",
            "abc-s3alias",
            "abc--ol-s3",
            "abc.mrap",
            "abc--x-s3",
            "abc--table-s3",
            "a b",
            "",
        ] {
            assert!(!valid_bucket(bad), "{bad:?}");
        }

        for ok in ["fr-par", "us-east-1", "auto", "a", &"a".repeat(32)] {
            assert!(valid_region(ok), "{ok}");
        }
        for bad in ["", "US-EAST-1", "eu_west", "eu.west", &"a".repeat(33)] {
            assert!(!valid_region(bad), "{bad:?}");
        }

        for ok in ["", "team/", "a/b-2/", &format!("{}/", "a".repeat(63))] {
            assert!(valid_prefix(ok), "{ok}");
        }
        assert!(valid_prefix(&"abcdefg/".repeat(16)));
        for bad in [
            "team",
            "/",
            "/team/",
            "a//",
            "Team/",
            "a_b/",
            "../",
            "a/../",
            &format!("{}/", "a".repeat(64)),
            &"abcdefg/".repeat(17),
        ] {
            assert!(!valid_prefix(bad), "{bad:?}");
        }
    }

    #[test]
    fn retention_choices_are_the_spec_values() {
        assert_eq!(RETENTION_DAYS, [7, 14, 30, 90]);
        assert!(RETENTION_DAYS.contains(&DEFAULT_RETENTION_DAYS));
        assert!(RETENTION_DAYS.contains(&SAFETY_RETENTION_DAYS));
        assert_eq!(DEFAULT_RETENTION_DAYS, 7);
        assert_eq!(SAFETY_RETENTION_DAYS, 30);
        assert_eq!(PART_SIZE, 32 * 1024 * 1024);
        assert_eq!(MAX_PARTS, 10_000);
        assert_eq!(MAX_RECIPIENTS, 2);
        assert_eq!(FORMAT, "cphb1");
    }

    #[test]
    fn enums_use_the_stored_names() {
        for f in Frequency::ALL {
            assert_eq!(
                serde_json::to_string(&f).unwrap(),
                format!("\"{}\"", f.as_str())
            );
            assert_eq!(Frequency::parse(f.as_str()), Some(f));
        }
        let names: Vec<&str> = Frequency::ALL.iter().map(|f| f.as_str()).collect();
        assert_eq!(names, ["6h", "daily", "weekly"]);

        let names: Vec<&str> = Provider::ALL.iter().map(|p| p.as_str()).collect();
        assert_eq!(names, ["s3", "supabase"]);
        for p in Provider::ALL {
            assert_eq!(
                serde_json::to_string(&p).unwrap(),
                format!("\"{}\"", p.as_str())
            );
            assert_eq!(Provider::parse(p.as_str()), Some(p));
        }

        let names: Vec<&str> = SetKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(
            names,
            [
                "schedule",
                "manual",
                "snapshot",
                "pre_restore",
                "pre_delete"
            ]
        );
        for k in SetKind::ALL {
            assert_eq!(
                serde_json::to_string(&k).unwrap(),
                format!("\"{}\"", k.as_str())
            );
            assert_eq!(SetKind::parse(k.as_str()), Some(k));
            assert_eq!(
                k.is_safety(),
                matches!(k, SetKind::PreRestore | SetKind::PreDelete)
            );
        }
        assert_eq!(Frequency::parse("Daily"), None);
        assert_eq!(Provider::parse("S3"), None);
        assert_eq!(SetKind::parse(""), None);
    }

    #[test]
    fn version_order() {
        assert!(version_at_least(Engine::Postgresql, "17", "16"));
        assert!(version_at_least(Engine::Postgresql, "17", "17"));
        assert!(!version_at_least(Engine::Postgresql, "16", "17"));
        assert!(version_at_least(Engine::Mariadb, "11.4", "10.11"));
        assert!(!version_at_least(Engine::Mariadb, "10.11", "11.4"));
        assert!(version_at_least(Engine::Mongodb, "8.0", "7.0"));
        assert!(version_at_least(Engine::Redis, "8", "8"));
        assert!(!version_at_least(Engine::Postgresql, "18", "17"));
        assert!(!version_at_least(Engine::Postgresql, "17", "15"));
        assert!(!version_at_least(Engine::Mysql, "11.4", "8.4"));
    }
}
