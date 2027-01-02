//! Catalogue des sauvegardes, commun au protocole, a l'agent et au plan de
//! controle : frequences, fournisseurs, sortes de jeux, limites, manifeste
//! `cphb1`, cles d'objet, regles des destinations S3 et image auxiliaire
//! epinglee par digest (`deploy/backup/helper.digest`, compilee ici).
//!
//! Format `cphb1` : le clair compresse (zstd) commence par une ligne JSON de
//! manifeste ([`Manifest::to_line`]), puis la charge (dump ou archive). Une
//! restauration manuelle reste possible : `age -d | zstd -d | tail -n +2`.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::text;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::databases::Engine;
use crate::ids::ServerId;
use crate::net;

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

/// Manifeste d'un objet, premiere ligne du clair compresse. Aucun secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub source: ManifestSource,
    /// Nom de la base ou de l'environnement sauvegarde (affichage).
    pub source_name: String,
    /// Secondes depuis l'epoque Unix.
    pub created_at: i64,
    pub ciphera_version: String,
}

/// Contenu d'un objet : dump logique d'une base, ou archive de volumes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManifestSource {
    Database { engine: Engine, version: String },
    Volumes { names: Vec<String> },
}

/// Manifeste refuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// Plus de [`MAX_MANIFEST_LEN`] octets.
    TooLong,
    /// JSON illisible, champ manquant ou inconnu.
    Syntax,
    /// `format` different de [`FORMAT`].
    Format,
    /// Valeur hors des regles (nom, version, volumes).
    Invalid,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ManifestError::TooLong => "manifeste trop long",
            ManifestError::Syntax => "manifeste illisible",
            ManifestError::Format => "format de sauvegarde inconnu",
            ManifestError::Invalid => "manifeste invalide",
        })
    }
}

impl std::error::Error for ManifestError {}

impl Manifest {
    /// JSON suivi de `\n`, de [`MAX_MANIFEST_LEN`] octets au plus. Refuse un
    /// manifeste que [`Manifest::parse_line`] refuserait.
    pub fn to_line(&self) -> Result<Vec<u8>, ManifestError> {
        self.check()?;
        let mut line = serde_json::to_vec(self).map_err(|_| ManifestError::Syntax)?;
        line.push(b'\n');
        if line.len() > MAX_MANIFEST_LEN {
            return Err(ManifestError::TooLong);
        }
        Ok(line)
    }

    /// Lit une ligne de manifeste, avec ou sans son `\n` final.
    pub fn parse_line(line: &[u8]) -> Result<Manifest, ManifestError> {
        if line.len() > MAX_MANIFEST_LEN {
            return Err(ManifestError::TooLong);
        }
        let json = line.strip_suffix(b"\n").unwrap_or(line);
        // Une seule ligne : le saut de ligne ne vient qu'a la fin.
        if json.contains(&b'\n') {
            return Err(ManifestError::Syntax);
        }
        let manifest: Manifest = serde_json::from_slice(json).map_err(|_| ManifestError::Syntax)?;
        manifest.check()?;
        Ok(manifest)
    }

    fn check(&self) -> Result<(), ManifestError> {
        if self.format != FORMAT {
            return Err(ManifestError::Format);
        }
        let valid = valid_source_name(&self.source_name)
            && self.created_at >= 0
            && valid_ciphera_version(&self.ciphera_version)
            && match &self.source {
                ManifestSource::Database { version, .. } => valid_engine_version(version),
                ManifestSource::Volumes { names } => {
                    !names.is_empty()
                        && names.len() <= MAX_MANIFEST_VOLUMES
                        && names.iter().all(|n| valid_volume_name(n))
                }
            };
        if valid {
            Ok(())
        } else {
            Err(ManifestError::Invalid)
        }
    }
}

/// Nom affiche de la source : 1 a 128 octets, sans caractere de controle ni
/// invisible.
fn valid_source_name(name: &str) -> bool {
    (1..=128).contains(&name.len()) && !name.chars().any(|c| c.is_control() || text::invisible(c))
}

/// Version d'un moteur : 1 a 16 octets `[0-9.]`.
fn valid_engine_version(version: &str) -> bool {
    (1..=16).contains(&version.len()) && version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

/// Version de Ciphera : 1 a 32 octets `[0-9A-Za-z.+-]`.
fn valid_ciphera_version(version: &str) -> bool {
    (1..=32).contains(&version.len())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

/// Nom de volume Docker : `[A-Za-z0-9][A-Za-z0-9_.-]*`, 255 octets au plus.
fn valid_volume_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=255).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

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
/// 253 octets au plus, derniere etiquette non numerique (pas de forme
/// d'adresse abregee comme `127.1`).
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
    let last_numeric = name
        .rsplit('.')
        .next()
        .is_some_and(|last| last.bytes().all(|b| b.is_ascii_digit()));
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
pub fn ip_allowed(ip: IpAddr, allow_private: bool) -> bool {
    !net::is_local_ip(ip) && (allow_private || !net::is_private_ip(ip))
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

/// Nom de bucket S3 : 3 a 63 caracteres `[a-z0-9.-]`, alphanumerique au
/// debut et a la fin, ni `..`, ni `.-`, ni `-.`, ni forme d'adresse IPv4.
pub fn valid_bucket(b: &str) -> bool {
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

    fn manifest() -> Manifest {
        Manifest {
            format: FORMAT.to_owned(),
            source: ManifestSource::Database {
                engine: Engine::Postgresql,
                version: "17".to_owned(),
            },
            source_name: "prod-main".to_owned(),
            created_at: 1_798_761_600,
            ciphera_version: "0.2.0".to_owned(),
        }
    }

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
    fn manifest_round_trip_and_bound() {
        let m = manifest();
        let line = m.to_line().unwrap();
        assert_eq!(line.last(), Some(&b'\n'));
        assert_eq!(line.iter().filter(|b| **b == b'\n').count(), 1);
        assert_eq!(Manifest::parse_line(&line).unwrap(), m);
        assert_eq!(Manifest::parse_line(&line[..line.len() - 1]).unwrap(), m);

        let volumes = Manifest {
            source: ManifestSource::Volumes {
                names: vec!["web_data".to_owned(), "cache.v2".to_owned()],
            },
            source_name: "production".to_owned(),
            ..manifest()
        };
        let line = volumes.to_line().unwrap();
        assert_eq!(Manifest::parse_line(&line).unwrap(), volumes);

        // Borne : 4096 octets admis, 4097 refuses (avant toute lecture JSON).
        let mut at_bound = line.clone();
        at_bound.pop();
        let pad = MAX_MANIFEST_LEN - at_bound.len();
        let mut padded = at_bound[..at_bound.len() - 1].to_vec();
        padded.extend(std::iter::repeat_n(b' ', pad - 1));
        padded.extend_from_slice(b"}\n");
        assert_eq!(padded.len(), MAX_MANIFEST_LEN);
        assert_eq!(Manifest::parse_line(&padded).unwrap(), volumes);
        let mut over = padded.clone();
        over.insert(over.len() - 2, b' ');
        assert_eq!(over.len(), MAX_MANIFEST_LEN + 1);
        assert_eq!(Manifest::parse_line(&over), Err(ManifestError::TooLong));
        assert_eq!(
            Manifest::parse_line(&vec![b' '; MAX_MANIFEST_LEN + 1]),
            Err(ManifestError::TooLong)
        );

        // Un manifeste trop long n'est jamais ecrit.
        let huge = Manifest {
            source: ManifestSource::Volumes {
                names: (0..MAX_MANIFEST_VOLUMES)
                    .map(|i| format!("{i}{}", "v".repeat(100)))
                    .collect(),
            },
            ..manifest()
        };
        assert_eq!(huge.to_line(), Err(ManifestError::TooLong));

        // Format inconnu.
        let other = Manifest {
            format: "cphb2".to_owned(),
            ..manifest()
        };
        let json = serde_json::to_vec(&other).unwrap();
        assert_eq!(Manifest::parse_line(&json), Err(ManifestError::Format));
        assert_eq!(other.to_line(), Err(ManifestError::Format));

        // Champ inconnu, a la racine ou dans la source.
        let mut value = serde_json::to_value(manifest()).unwrap();
        value["extra"] = serde_json::json!(1);
        let json = serde_json::to_vec(&value).unwrap();
        assert_eq!(Manifest::parse_line(&json), Err(ManifestError::Syntax));
        let mut value = serde_json::to_value(manifest()).unwrap();
        value["source"]["extra"] = serde_json::json!("x");
        let json = serde_json::to_vec(&value).unwrap();
        assert_eq!(Manifest::parse_line(&json), Err(ManifestError::Syntax));

        // Deux lignes, JSON casse, vide.
        let mut two = manifest().to_line().unwrap();
        two.extend_from_slice(b"{}\n");
        assert_eq!(Manifest::parse_line(&two), Err(ManifestError::Syntax));
        assert_eq!(Manifest::parse_line(b"{"), Err(ManifestError::Syntax));
        assert_eq!(Manifest::parse_line(b""), Err(ManifestError::Syntax));

        // Valeurs hors regles.
        for bad in [
            Manifest {
                source_name: String::new(),
                ..manifest()
            },
            Manifest {
                source_name: "a\nb".to_owned(),
                ..manifest()
            },
            Manifest {
                source_name: "app\u{202E}x".to_owned(),
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Database {
                    engine: Engine::Postgresql,
                    version: "17; DROP".to_owned(),
                },
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Volumes { names: Vec::new() },
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Volumes {
                    names: vec!["../etc".to_owned()],
                },
                ..manifest()
            },
            Manifest {
                created_at: -1,
                ..manifest()
            },
            Manifest {
                ciphera_version: String::new(),
                ..manifest()
            },
        ] {
            assert_eq!(bad.to_line(), Err(ManifestError::Invalid), "{bad:?}");
            let json = serde_json::to_vec(&bad).unwrap();
            assert_eq!(
                Manifest::parse_line(&json),
                Err(ManifestError::Invalid),
                "{bad:?}"
            );
        }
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
        for ip in ["1.1.1.1", "2606:4700::1111", "64:ff9b::808:808"] {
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
