//! Sauvegardes et restauration (v0.2, tranche 4) : destinations S3 de chaque
//! serveur (identifiants scelles, en ecriture seule), cles age par serveur,
//! cle de secours de l'instance, planification et interrupteurs par cible.
//! Le catalogue commun avec l'agent (frequences, fournisseurs, limites,
//! manifeste, regles d'endpoint et de bucket) vit dans `shared::backups`.
//!
//! Aucun secret ne sort de ce module autrement que dans [`Credentials`] ou un
//! `Zeroizing<String>` (identite age, secret de la cle de secours) : jamais
//! dans un journal, une erreur, un `Debug` ou un audit.

pub mod keys;
pub mod s3;
pub mod store;

use std::fmt;

use jiff::Timestamp;
use shared::backups::{EndpointError, Frequency, Provider};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Champ refuse par la validation ([`BackupError::Invalid`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// Hors de `shared::backups::valid_bucket`.
    Bucket,
    /// Hors de `shared::backups::valid_region`.
    Region,
    /// Hors de `shared::backups::valid_prefix`.
    Prefix,
    /// Quota hors de 1 a 1 000 000 Go.
    Quota,
    /// Cle d'acces vide, trop longue ou hors ASCII imprimable.
    AccessKey,
    /// Cle secrete vide, trop longue ou hors ASCII imprimable.
    SecretKey,
    /// Heure hors de 0 a 23.
    Hour,
    /// Retention hors de `shared::backups::RETENTION_DAYS`.
    Retention,
    /// Fuseau hors de la base IANA embarquee.
    Timezone,
}

impl Field {
    pub fn as_str(self) -> &'static str {
        match self {
            Field::Bucket => "bucket",
            Field::Region => "region",
            Field::Prefix => "prefix",
            Field::Quota => "quota_gb",
            Field::AccessKey => "access_key",
            Field::SecretKey => "secret_key",
            Field::Hour => "hour",
            Field::Retention => "retention_days",
            Field::Timezone => "timezone",
        }
    }
}

/// Refus et pannes du domaine. Aucune variante ne porte de valeur secrete,
/// et `Display` ne rend que des textes fixes (jamais celui de sqlx).
#[derive(Debug)]
pub enum BackupError {
    /// 404 : serveur, destination, cle ou cible introuvable.
    NotFound,
    /// 409 `no_destination` : aucune destination courante (ou cles effacees).
    NoDestination,
    /// 422 `invalid_destination` : endpoint refuse.
    InvalidDestination(EndpointError),
    /// 422 `invalid_<champ>`.
    Invalid(Field),
    /// 422 `credentials_required` : endpoint, bucket ou fournisseur change
    /// sans les deux cles (D3), ou une seule cle fournie.
    CredentialsRequired,
    /// 502 `destination_unreachable`.
    DestinationUnreachable,
    /// 502 `destination_denied`.
    DestinationDenied,
    /// 502 `no_such_bucket`.
    NoSuchBucket,
    /// 409 `destination_full`.
    DestinationFull,
    /// 409 `agent_outdated`.
    AgentOutdated,
    /// 429 `backup_too_soon`.
    TooSoon,
    /// 422 `too_large`.
    TooLarge,
    /// 409 `engine_mismatch`.
    EngineMismatch,
    /// 409 `version_too_old`.
    VersionTooOld,
    /// 409 `restore_in_progress`.
    RestoreInProgress,
    /// 409 `op_pending`.
    OpPending,
    /// 409 `backup_running` : un travail tourne sur le serveur.
    Running,
    /// 409 `nothing_to_back_up`.
    NothingToBackUp,
    /// 409 `safety_backup_failed`.
    SafetyBackupFailed,
    /// Chiffre illisible (coffre, etiquette), valeur non UTF-8 ou
    /// chiffrement impossible.
    Seal,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for BackupError {
    fn from(e: sqlx::Error) -> Self {
        BackupError::Db(e)
    }
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            BackupError::NotFound => "introuvable",
            BackupError::NoDestination => "aucune destination de sauvegarde",
            BackupError::InvalidDestination(_) => "destination invalide",
            BackupError::Invalid(_) => "valeur invalide",
            BackupError::CredentialsRequired => "les deux cles sont a ressaisir",
            BackupError::DestinationUnreachable => "destination injoignable",
            BackupError::DestinationDenied => "acces refuse par la destination",
            BackupError::NoSuchBucket => "bucket introuvable",
            BackupError::DestinationFull => "quota de la destination atteint",
            BackupError::AgentOutdated => "agent trop ancien",
            BackupError::TooSoon => "trop de sauvegardes demandees",
            BackupError::TooLarge => "sauvegarde trop volumineuse",
            BackupError::EngineMismatch => "moteur different",
            BackupError::VersionTooOld => "version de la cible trop ancienne",
            BackupError::RestoreInProgress => "restauration en cours",
            BackupError::OpPending => "une operation est en attente",
            BackupError::Running => "un travail de sauvegarde est en cours",
            BackupError::NothingToBackUp => "rien a sauvegarder",
            BackupError::SafetyBackupFailed => "sauvegarde de securite impossible",
            BackupError::Seal => "secret de sauvegarde illisible",
            // Jamais le texte de sqlx (requete, detail de la ligne refusee).
            BackupError::Db(_) => "base du plan de controle indisponible",
        };
        f.write_str(text)
    }
}

impl std::error::Error for BackupError {}

/// Destination courante d'un serveur, sans secret : seul l'indice de la
/// cle d'acces en sort (D3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationView {
    pub id: Uuid,
    pub server_id: Uuid,
    pub provider: Provider,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub access_key_hint: String,
    pub quota_gb: Option<i32>,
    pub verified_at: Option<Timestamp>,
}

/// Destination saisie (validee par [`store::set_destination`]). Les cles
/// sont facultatives quand ni l'endpoint, ni le bucket, ni le fournisseur ne
/// changent. `Debug` masque.
#[derive(Clone)]
pub struct NewDestination {
    pub provider: Provider,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub access_key: Option<Zeroizing<String>>,
    pub secret_key: Option<Zeroizing<String>>,
    pub quota_gb: Option<i32>,
}

impl fmt::Debug for NewDestination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewDestination")
            .field("provider", &self.provider)
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("path_style", &self.path_style)
            .field("access_key", &self.access_key.as_ref().map(|_| "<masque>"))
            .field("secret_key", &self.secret_key.as_ref().map(|_| "<masque>"))
            .field("quota_gb", &self.quota_gb)
            .finish()
    }
}

/// Identifiants S3 en clair d'une destination (signature des requetes par le
/// plan de controle, jamais envoyes a un noeud). `Debug` masque.
pub struct Credentials {
    pub access_key: Zeroizing<String>,
    pub secret_key: Zeroizing<String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("access_key", &"<masque>")
            .field("secret_key", &"<masque>")
            .finish()
    }
}

/// Planification d'un serveur (D7). `next_run_at` est calcule par la
/// planification ; il est ignore a l'enregistrement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub enabled: bool,
    pub frequency: Frequency,
    pub hour: u8,
    pub timezone: String,
    pub retention_days: u16,
    pub next_run_at: Option<Timestamp>,
}

impl Default for Schedule {
    /// Quotidienne a 03:00 UTC, 7 jours, activee.
    fn default() -> Self {
        Schedule {
            enabled: true,
            frequency: Frequency::Daily,
            hour: 3,
            timezone: "UTC".into(),
            retention_days: shared::backups::DEFAULT_RETENTION_DAYS,
            next_run_at: None,
        }
    }
}

/// Cible d'une sauvegarde : une base managee ou les volumes d'un
/// environnement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    Database(Uuid),
    Environment(Uuid),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_never_shows_sqlx_text() {
        let e = BackupError::Db(sqlx::Error::Protocol("detail interne".into()));
        assert!(!e.to_string().contains("detail interne"));
    }
}
