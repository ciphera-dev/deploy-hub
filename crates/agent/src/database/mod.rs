//! Bases de donnees managees sur ce noeud (v8 de `proto`).
//!
//! Chaque base tourne dans un conteneur non publie (`engines`), seul avec
//! ses replicas sur son reseau interne `ciphera-db-<uuid>` (`internal:
//! true`, pont `cphd<hex>` refuse vers l'hote par `egress`), avec son volume
//! nomme. Les mots de passe sont deposes dans le conteneur par l'API
//! d'archive avant son premier demarrage (`docker::SecretFile`) : jamais en
//! variable d'environnement, en argument, en etiquette, dans un fichier de
//! l'hote ni dans l'etat local. Les comptes initiaux sont crees a partir
//! d'empreintes quand le moteur le permet : SCRAM pour PostgreSQL
//! (`scram`), `mysql_native_password` pour MariaDB, `#sha256` pour Redis.
//! Moteurs : PostgreSQL, MySQL, MariaDB, MongoDB et Redis (`engines`).
//!
//! A chaque `EnsureDatabase`, tout conteneur du reseau de la base qui n'est
//! ni la base, ni un de ses replicas, ni un conteneur de l'environnement lie
//! est detache (D9) ; `RemoveDatabase` detache tout, puis supprime
//! conteneurs, volumes et reseau (`runner`).
//!
//! Replicas en lecture (PostgreSQL seulement, D8) : etat voulu
//! `spec.replicas`, applique a chaque `EnsureDatabase` (`runner`,
//! `engines::replica_spec`) ; un replica copie le primaire une fois, avec son
//! slot, en compte replication, puis tourne en attente (lecture seule).
//!
//! Ordres d'une base executes un a un dans leur ordre d'arrivee (`Turn`,
//! revue Q09 N2). Rotation et redemarrage (`Databases::op`) : rejouables
//! avec le meme `op_id` ; `ok: false` seulement quand l'operation n'a
//! certainement pas ete appliquee (`Failure`), issue inconnue jamais
//! accusee (voir `runner`).
//!
//! Rapports bornes (I4) : `DatabaseStatus` ne cite que les replicas de la
//! spec, les messages viennent de la liste fixe `messages`, et tout rapport
//! est verifie par `AgentToControl::validate` avant l'envoi. La sortie des
//! execs n'est jamais journalisee ni remontee.

pub mod engines;
pub mod runner;
pub mod scram;

use proto::{AgentToControl, ControlToAgent, DatabaseState, DatabaseStatus};
pub use runner::{DatabaseConfig, Databases, Turn};

/// Intervalle des mesures (connexions actives), et rapport periodique.
pub const MEASURE_EVERY: std::time::Duration = std::time::Duration::from_secs(60);
/// La taille (`du -sb`) est relevee une mesure sur `SIZE_EVERY` (5 min).
pub const SIZE_EVERY: u32 = 5;

/// Messages des rapports des bases : liste fixe, jamais la sortie d'un exec
/// ni d'un moteur (`proto::MAX_DATABASE_MESSAGE` octets au plus chacun).
pub mod messages {
    pub const INVALID_ORDER: &str = "Ordre refusé par l'agent : valeurs hors limites.";
    pub const UNSUPPORTED_ENGINE: &str = "Moteur pas encore pris en charge par cet agent.";
    pub const IMAGE_OUTSIDE_CATALOG: &str = "Image hors catalogue.";
    pub const IMAGE_NOT_FOUND: &str = "Image introuvable.";
    pub const NETWORK_FAILED: &str = "Réseau de la base indisponible.";
    pub const START_FAILED: &str = "Démarrage de la base impossible.";
    pub const NOT_READY: &str = "La base n'a pas démarré à temps.";
    /// Initialisation interrompue (jamais rejouee par l'image).
    pub const INIT_INCOMPLETE: &str = "Initialisation de la base incomplète.";
    pub const NO_RANDOM: &str = "Aléatoire du système indisponible.";
    /// Replicas demandes pour un autre moteur que PostgreSQL (D8).
    pub const REPLICAS_POSTGRES_ONLY: &str = "Réplicas disponibles seulement pour PostgreSQL.";
    /// Replica demarre, mais pas encore en attente avec un flux de WAL etabli
    /// (copie initiale en cours, primaire injoignable, slot perdu).
    pub const REPLICA_NOT_SYNCED: &str = "Réplica pas encore synchronisé avec la base.";
    /// `DatabaseOp` dont le mot de passe est refuse (`valid_password`) :
    /// certainement pas applique.
    pub const PASSWORD_REFUSED: &str = "Mot de passe refusé par l'agent.";
    /// Moteur indisponible avant l'instruction (conteneur arrete, garde
    /// « prete » en echec) : certainement pas appliquee.
    pub const ENGINE_UNAVAILABLE: &str = "Base indisponible.";
    /// Base inconnue de ce serveur (ni spec, ni conteneur).
    pub const DATABASE_MISSING: &str = "Base absente de ce serveur.";
    /// Garde « prete » sans reponse avant l'instruction.
    pub const TIMEOUT: &str = "Délai dépassé.";
    /// Instruction refusee par le moteur, sans ambiguite (PostgreSQL :
    /// erreur du script, jamais une connexion perdue).
    pub const ENGINE_REFUSED: &str = "Instruction refusée par la base.";

    /// Tous les messages (verifies par les tests).
    pub const ALL: [&str; 16] = [
        INVALID_ORDER,
        UNSUPPORTED_ENGINE,
        IMAGE_OUTSIDE_CATALOG,
        IMAGE_NOT_FOUND,
        NETWORK_FAILED,
        START_FAILED,
        NOT_READY,
        INIT_INCOMPLETE,
        NO_RANDOM,
        REPLICAS_POSTGRES_ONLY,
        REPLICA_NOT_SYNCED,
        PASSWORD_REFUSED,
        ENGINE_UNAVAILABLE,
        DATABASE_MISSING,
        TIMEOUT,
        ENGINE_REFUSED,
    ];
}

/// Operation (`DatabaseOp`) certainement pas appliquee : accusee
/// `ok: false` avec le message fixe `message(f)`, et enregistree. Une issue
/// inconnue n'est jamais un `Failure` : ni accuse, ni enregistrement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Mot de passe hors forme (`valid_password`).
    Refused,
    /// Moteur indisponible avant l'instruction.
    EngineUnavailable,
    /// Base inconnue de ce serveur.
    DatabaseMissing,
    /// Garde « prete » sans reponse avant l'instruction.
    Timeout,
    /// Aleatoire du systeme indisponible (sel du verificateur).
    NoRandom,
    /// Instruction refusee par le moteur (`engines::certainly_refused`).
    EngineRefused,
    /// `Restart` : base pas prete a temps apres le redemarrage.
    NotReady,
    /// `Restart` : initialisation incomplete constatee apres le redemarrage.
    InitIncomplete,
}

/// Message fixe d'un echec d'operation.
pub fn message(f: Failure) -> &'static str {
    match f {
        Failure::Refused => messages::PASSWORD_REFUSED,
        Failure::EngineUnavailable => messages::ENGINE_UNAVAILABLE,
        Failure::DatabaseMissing => messages::DATABASE_MISSING,
        Failure::Timeout => messages::TIMEOUT,
        Failure::NoRandom => messages::NO_RANDOM,
        Failure::EngineRefused => messages::ENGINE_REFUSED,
        Failure::NotReady => messages::NOT_READY,
        Failure::InitIncomplete => messages::INIT_INCOMPLETE,
    }
}

/// Reponse a un ordre de base hors limites (I2), pour que le plan de
/// controle ne l'attende pas sans fin : `EnsureDatabase` => `DatabaseStatus`
/// `Failed` ; `DatabaseOp` => `DatabaseOpResult { ok: false }` (mot de passe
/// certainement pas applique). `None` pour un ordre valide ou un autre
/// ordre. Aucune valeur de l'ordre n'est reprise, hors ses identifiants.
pub fn refusal(msg: &ControlToAgent) -> Option<AgentToControl> {
    if msg.validate().is_ok() {
        return None;
    }
    match msg {
        ControlToAgent::EnsureDatabase(spec) => {
            Some(AgentToControl::DatabaseStatus(DatabaseStatus {
                database_id: spec.database_id,
                state: DatabaseState::Failed {
                    message: messages::INVALID_ORDER.to_string(),
                },
                replicas: Vec::new(),
                used_bytes: None,
                connections: None,
            }))
        }
        ControlToAgent::DatabaseOp {
            op_id, database_id, ..
        } => Some(AgentToControl::DatabaseOpResult {
            op_id: *op_id,
            database_id: *database_id,
            ok: false,
            message: Some(messages::PASSWORD_REFUSED.to_string()),
        }),
        _ => None,
    }
}
