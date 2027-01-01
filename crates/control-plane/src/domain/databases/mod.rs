//! Bases de donnees managees (v0.2, tranche 3) : etat voulu de chaque base,
//! mots de passe scelles, lien a un environnement, replicas et operations.
//! Le catalogue (moteurs, versions, images epinglees, noms) vit dans
//! `shared::databases`, commun avec l'agent.
//!
//! Aucun mot de passe ne sort de ce module autrement que dans [`Secrets`]
//! (valeurs effacees a leur liberation, `Debug` masque) : jamais dans un
//! journal, une erreur ou un audit.

pub mod link;
pub mod ops;
pub mod readiness;
pub mod store;

use std::fmt;

use jiff::Timestamp;
use shared::databases::Engine;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::domain::environments::ServerRefusal;

/// Version minimale du protocole de l'agent qui sait faire tourner une base
/// (ordres `EnsureDatabase`, `RemoveDatabase`, `DatabaseOp` de la v8, D12).
pub const MIN_AGENT_PROTO: i32 = 8;

/// Base managee, telle que la lit le plan de controle (sans secret).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Database {
    pub id: Uuid,
    pub name: String,
    pub engine: Engine,
    pub version: String,
    pub image: String,
    pub server_id: Uuid,
    pub storage_gb: i32,
    pub state: DbState,
    pub state_message: Option<String>,
    pub used_bytes: Option<i64>,
    pub connections: Option<i32>,
    pub link: Option<Link>,
    pub replicas: Vec<Replica>,
    pub pending_op: Option<PendingOp>,
    pub auto_created: bool,
    pub created_at: Timestamp,
}

/// Environnement relie et nom de la variable geree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub project_id: Uuid,
    pub project: String,
    pub environment_id: Uuid,
    pub environment: String,
    pub variable: String,
}

/// Replica en lecture (PostgreSQL), numerote de 1 a 3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replica {
    pub index: u8,
    pub state: DbState,
    pub state_message: Option<String>,
}

/// Operation en attente de l'accuse de l'agent (une au plus par base).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOp {
    pub id: Uuid,
    pub kind: OpKind,
    pub requested_at: Timestamp,
    /// Dernier envoi a l'agent (`None` : jamais partie, agent hors ligne).
    pub sent_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// Rotation du mot de passe du compte application (D7).
    Rotate,
    Restart,
}

impl OpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::Rotate => "rotate",
            OpKind::Restart => "restart",
        }
    }

    pub fn parse(s: &str) -> Option<OpKind> {
        match s {
            "rotate" => Some(OpKind::Rotate),
            "restart" => Some(OpKind::Restart),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbState {
    Creating,
    Running,
    Failed,
}

impl DbState {
    pub fn as_str(self) -> &'static str {
        match self {
            DbState::Creating => "creating",
            DbState::Running => "running",
            DbState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<DbState> {
        match s {
            "creating" => Some(DbState::Creating),
            "running" => Some(DbState::Running),
            "failed" => Some(DbState::Failed),
            _ => None,
        }
    }
}

/// Refus et pannes du domaine. Aucune variante ne porte de valeur secrete,
/// et `Display` ne rend que des textes fixes (jamais celui de sqlx).
#[derive(Debug)]
pub enum DbError {
    /// 404 `database_not_found`.
    NotFound,
    /// 422 `invalid_name`.
    InvalidName,
    /// 409 `name_taken`.
    NameTaken,
    /// 422 `unknown_version` : version hors catalogue pour ce moteur.
    UnknownVersion,
    /// 422 : stockage hors de `STORAGE_CHOICES_GB`.
    InvalidStorage,
    /// 422 `storage_shrink`.
    StorageShrink,
    /// 409 `server_draining`, `server_revoked`, ou serveur inconnu.
    Server(ServerRefusal),
    /// 409 `agent_outdated` : agent jamais connecte ou protocole < 8.
    AgentOutdated,
    /// 422 `replicas_unsupported`.
    ReplicasUnsupported,
    /// 422 `too_many_replicas`.
    TooManyReplicas,
    /// 409 `op_pending` (D15).
    OpPending,
    /// 409 `no_pending_op` : aucune operation en attente a relancer.
    NoPendingOp,
    /// 409 `agent_offline` : agent du serveur de la base hors ligne (ou file
    /// d'envoi pleine) : rien n'est envoye ni audite.
    AgentOffline,
    /// 409 `op_abandoned` : l'operation ne pouvait pas repartir (ordre hors
    /// limites ou mot de passe illisible) ; elle est close en echec.
    OpAbandoned,
    /// 429 `retry_too_soon` : operation envoyee il y a moins de
    /// `ops::OP_RETRY_MIN_SECS`.
    RetryTooSoon,
    /// 409 `database_other_server`.
    OtherServer,
    /// 409 `move_in_progress`.
    MoveInProgress,
    /// 409 `variable_exists`.
    VariableExists,
    /// 409 `variable_managed_by_database`.
    VariableManaged,
    /// 409 `environment_has_database`.
    EnvironmentHasDatabase,
    /// 404 `environment_not_found` : environnement du lien introuvable.
    EnvironmentNotFound,
    /// 422 `invalid_variable` : nom refuse par `variables::valid_key`.
    InvalidVariable,
    /// 409 `already_linked` : base deja reliee a un autre environnement (ou
    /// sous une autre variable) ; la delier d'abord.
    AlreadyLinked,
    /// 409 `too_many_databases` : `link::MAX_LINKS` bases deja reliees a
    /// l'environnement.
    TooManyLinks,
    /// 422 `variables_too_large` : plafonds des variables du projet
    /// (`variables::check_caps`) depasses par la variable geree.
    VariablesTooLarge,
    /// Chiffre illisible (coffre, etiquette) ou mot de passe non UTF-8.
    Seal,
    /// Generateur du systeme indisponible.
    Rng,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for DbError {
    fn from(e: sqlx::Error) -> Self {
        DbError::Db(e)
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::NotFound => f.write_str("base introuvable"),
            DbError::InvalidName => f.write_str("nom de base invalide"),
            DbError::NameTaken => f.write_str("nom de base deja pris"),
            DbError::UnknownVersion => f.write_str("version inconnue pour ce moteur"),
            DbError::InvalidStorage => f.write_str("taille de stockage non proposee"),
            DbError::StorageShrink => f.write_str("le stockage ne peut qu'augmenter"),
            DbError::Server(ServerRefusal::Unknown) => f.write_str("serveur inconnu"),
            DbError::Server(ServerRefusal::Revoked) => f.write_str("serveur revoque"),
            DbError::Server(ServerRefusal::Draining) => f.write_str("serveur en drainage"),
            DbError::AgentOutdated => f.write_str("agent trop ancien"),
            DbError::ReplicasUnsupported => f.write_str("replicas non pris en charge"),
            DbError::TooManyReplicas => f.write_str("trop de replicas"),
            DbError::OpPending => f.write_str("une operation est en attente"),
            DbError::NoPendingOp => f.write_str("aucune operation en attente"),
            DbError::AgentOffline => f.write_str("agent hors ligne"),
            DbError::OpAbandoned => f.write_str("operation close en echec"),
            DbError::RetryTooSoon => f.write_str("operation envoyee a l'instant"),
            DbError::OtherServer => f.write_str("environnement sur un autre serveur"),
            DbError::MoveInProgress => f.write_str("deplacement en cours"),
            DbError::VariableExists => f.write_str("variable deja presente"),
            DbError::VariableManaged => f.write_str("variable geree par une base"),
            DbError::EnvironmentHasDatabase => f.write_str("environnement relie a une base"),
            DbError::EnvironmentNotFound => f.write_str("environnement introuvable"),
            DbError::InvalidVariable => f.write_str("nom de variable invalide"),
            DbError::AlreadyLinked => f.write_str("base deja reliee"),
            DbError::TooManyLinks => f.write_str("trop de bases reliees a l'environnement"),
            DbError::VariablesTooLarge => f.write_str("variables du projet trop volumineuses"),
            DbError::Seal => f.write_str("secret de la base illisible"),
            DbError::Rng => f.write_str("generateur aleatoire indisponible"),
            // Jamais le texte de sqlx (requete, detail de la ligne refusee).
            DbError::Db(_) => f.write_str("base du plan de controle indisponible"),
        }
    }
}

impl std::error::Error for DbError {}

/// Demande de creation (validee par [`store::create`]).
#[derive(Debug, Clone, Copy)]
pub struct NewDatabase<'a> {
    pub name: &'a str,
    pub engine: Engine,
    pub version: &'a str,
    pub server: Uuid,
    pub storage_gb: u32,
    pub auto_created: bool,
    pub actor: Uuid,
}

/// Mots de passe en clair d'une base : application (revele), administration
/// (agent seulement), replication (PostgreSQL). `Debug` masque.
pub struct Secrets {
    pub app: Zeroizing<String>,
    pub admin: Zeroizing<String>,
    pub replication: Option<Zeroizing<String>>,
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("app", &"<masque>")
            .field("admin", &"<masque>")
            .field(
                "replication",
                &self.replication.as_ref().map(|_| "<masque>"),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use proto::{ControlToAgent, DatabaseOpKind, DatabaseSpec, EnvValue, ImageRef};
    use shared::ids::DatabaseId;

    use super::*;

    /// `MIN_AGENT_PROTO` suit `proto::min_version` des trois ordres des bases
    /// (revue Q02, M4) : passer ces ordres en v9 fait echouer ce test.
    #[test]
    fn min_agent_proto_follows_the_protocol() {
        let id = DatabaseId(Uuid::nil());
        let password = || EnvValue::new("x".repeat(32));
        let orders = [
            ControlToAgent::EnsureDatabase(DatabaseSpec {
                database_id: id,
                engine: Engine::Redis,
                image: ImageRef(String::new()),
                name: "main".into(),
                link: None,
                replicas: Vec::new(),
                app_password: password(),
                admin_password: password(),
                replication_password: None,
            }),
            ControlToAgent::RemoveDatabase { database_id: id },
            ControlToAgent::DatabaseOp {
                op_id: Uuid::nil(),
                database_id: id,
                op: DatabaseOpKind::Restart,
            },
        ];
        for order in &orders {
            assert_eq!(
                i32::from(proto::min_version(order)),
                MIN_AGENT_PROTO,
                "{order:?}"
            );
        }
    }

    #[test]
    fn display_never_shows_sqlx_text() {
        let e = DbError::Db(sqlx::Error::Protocol("detail interne".into()));
        assert!(!e.to_string().contains("detail interne"));
    }
}
