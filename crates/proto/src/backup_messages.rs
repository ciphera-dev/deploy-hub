//! Messages des rapports des sauvegardes et des restaurations
//! (`BackupOutcome::Failed`, `AgentToControl::RestoreFinished`) : liste
//! fixe, commune a l'agent, qui les emet, et au plan de controle, qui ne
//! reprend tel quel qu'un message de cette liste (tout autre texte devient
//! [`UNKNOWN`]). Jamais la reponse d'un serveur S3, ni la sortie d'un exec ou
//! d'un moteur ; `MAX_DATABASE_MESSAGE` octets au plus chacun.

/// Un autre travail (sauvegarde ou restauration) tourne deja sur le noeud.
pub const BUSY: &str = "Un autre travail de sauvegarde est en cours sur ce serveur.";
/// Base ou environnement inconnu du noeud.
pub const UNKNOWN_SOURCE: &str = "Source absente de ce serveur.";
/// Base arretee ou pas encore prete.
pub const DATABASE_NOT_READY: &str = "La base n'est pas prête.";
/// Dump logique en echec (code de sortie non nul, flux coupe).
pub const DUMP_FAILED: &str = "Export de la base impossible.";
/// Lecture ou ecriture des volumes en echec.
pub const VOLUME_FAILED: &str = "Copie des volumes impossible.";
/// Envoi d'une partie refuse ou interrompu.
pub const UPLOAD_FAILED: &str = "Envoi vers le stockage impossible.";
/// URL presignee expiree sans remplacement a temps.
pub const URL_EXPIRED: &str = "Adresse du stockage expirée.";
/// Plus de `MAX_PARTS` parties.
pub const TOO_LARGE: &str = "Sauvegarde trop volumineuse.";
/// Lecture de l'objet refusee ou interrompue.
pub const DOWNLOAD_FAILED: &str = "Lecture de la sauvegarde impossible.";
/// Taille ou empreinte differente de celles de l'element, ou objet remplace
/// entre les deux passes (`If-Match`).
pub const INTEGRITY_FAILED: &str = "Sauvegarde altérée : taille ou empreinte différente.";
/// L'identite ne dechiffre pas l'objet.
pub const WRONG_KEY: &str = "Sauvegarde chiffrée pour une autre clé.";
/// Manifeste illisible, ou source, moteur ou nom differents de l'attendu.
pub const MANIFEST_MISMATCH: &str = "La sauvegarde ne correspond pas à la cible.";
/// Application en echec, cible intacte.
pub const RESTORE_FAILED: &str = "Restauration impossible.";
/// Application interrompue : la cible a pu etre modifiee.
pub const RESTORE_PARTIAL: &str = "Restauration interrompue : la cible a pu être modifiée.";
/// `CancelRun` recu.
pub const CANCELLED: &str = "Travail annulé.";
/// Agent redemarre ou lien coupe pendant le travail.
pub const INTERRUPTED: &str = "Travail interrompu.";
/// Adresse du stockage refusee par la garde d'adresse (`ip_allowed`).
pub const ENDPOINT_REFUSED: &str = "Adresse du stockage refusée.";
/// Ordre de sauvegarde ou de restauration hors limites (`validate`) : refus
/// explicite de l'agent, jamais execute.
pub const INVALID_ORDER: &str = "Ordre de sauvegarde refusé par l'agent : valeurs hors limites.";

/// Tous les messages (verifies par les tests).
pub const ALL: [&str; 18] = [
    BUSY,
    UNKNOWN_SOURCE,
    DATABASE_NOT_READY,
    DUMP_FAILED,
    VOLUME_FAILED,
    UPLOAD_FAILED,
    URL_EXPIRED,
    TOO_LARGE,
    DOWNLOAD_FAILED,
    INTEGRITY_FAILED,
    WRONG_KEY,
    MANIFEST_MISMATCH,
    RESTORE_FAILED,
    RESTORE_PARTIAL,
    CANCELLED,
    INTERRUPTED,
    ENDPOINT_REFUSED,
    INVALID_ORDER,
];

/// Texte retenu par le plan de controle pour un message hors de la liste
/// (agent plus recent, rapport forge). Jamais emis par l'agent.
pub const UNKNOWN: &str = "Cause inconnue.";

/// Message de la liste fixe egal a `message`, sinon `None`.
pub fn known(message: &str) -> Option<&'static str> {
    ALL.iter().copied().find(|m| *m == message)
}

/// Message de la liste fixe egal a `message`, sinon [`UNKNOWN`].
pub fn known_or_unknown(message: &str) -> &'static str {
    known(message).unwrap_or(UNKNOWN)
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
        assert!(UNKNOWN.len() <= MAX_DATABASE_MESSAGE && !ALL.contains(&UNKNOWN));
    }

    #[test]
    fn only_listed_messages_are_known() {
        assert_eq!(known(CANCELLED), Some(CANCELLED));
        assert_eq!(known("Travail annulé"), None);
        assert_eq!(known(""), None);
        assert_eq!(known_or_unknown("HTTP 403"), UNKNOWN);
    }
}
