//! Messages des rapports des bases (`DatabaseState::Failed`,
//! `DatabaseOpResult`) : liste fixe, commune a l'agent, qui les emet, et au
//! plan de controle, qui ne reprend tel quel qu'un message de cette liste
//! (revue Q13, M4). Jamais la sortie d'un exec ni d'un moteur ;
//! `MAX_DATABASE_MESSAGE` octets au plus chacun.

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
/// Instruction refusee par le moteur, sans ambiguite (PostgreSQL : erreur du
/// script, jamais une connexion perdue).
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

/// Message de la liste fixe egal a `message`, sinon `None` (texte inconnu :
/// agent plus recent, ou rapport forge).
pub fn known(message: &str) -> Option<&'static str> {
    ALL.iter().copied().find(|m| *m == message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_DATABASE_MESSAGE;

    #[test]
    fn messages_are_distinct_and_bounded() {
        for (i, m) in ALL.iter().enumerate() {
            assert!(!m.is_empty() && m.len() <= MAX_DATABASE_MESSAGE, "{m}");
            assert!(!ALL[..i].contains(m), "{m} en double");
        }
    }

    #[test]
    fn only_listed_messages_are_known() {
        assert_eq!(known(NOT_READY), Some(NOT_READY));
        assert_eq!(known("La base n'a pas démarré à temps"), None);
        assert_eq!(known(""), None);
        assert_eq!(known("mot de passe: secret"), None);
    }
}
