//! Serveurs distants : jetons de jonction (`/api/servers/join-tokens…`,
//! proprietaire seulement).

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use zeroize::Zeroizing;

/// Corps de `POST /api/servers/join-tokens`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewJoinToken {
    /// Nom du futur serveur : 1 a 64 caracteres parmi lettres ASCII,
    /// chiffres, `-`, `_` et `.` ; `local` est reserve ; unique (sans tenir
    /// compte de la casse) parmi les serveurs distants non revoques et les
    /// jetons en attente.
    pub name: String,
    /// Mot de passe du compte (re-authentification).
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Zeroizing<String>,
    /// Code du second facteur (application d'authentification ou code de
    /// secours) : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for NewJoinToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewJoinToken")
            .field("name", &self.name)
            .field("password", &"<masque>")
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Reponse de la creation : la commande et la chaine de jonction (qui
/// contiennent le jeton) ne sont montrees qu'ici, une seule fois.
#[derive(Serialize, ToSchema)]
pub struct CreatedJoinToken {
    /// Identifiant du jeton (suivi de l'etat, jamais le jeton).
    pub id: String,
    /// Commande a lancer en root sur le serveur a ajouter.
    #[schema(value_type = String)]
    pub command: Zeroizing<String>,
    /// Chaine de jonction `cj1_…` : URL directe du panneau (IPv4), empreinte
    /// de sa cle publique et jeton a usage unique.
    #[schema(value_type = String)]
    pub join: Zeroizing<String>,
    /// RFC 3339 ; au-dela, le jeton est refuse.
    pub expires_at: String,
}

impl fmt::Debug for CreatedJoinToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatedJoinToken")
            .field("id", &self.id)
            .field("command", &"<masque>")
            .field("join", &"<masque>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Etat d'un jeton de jonction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum JoinTokenState {
    /// Pas encore utilise, pas expire.
    Pending,
    /// Utilise par un agent, certificat pas encore emis.
    Connecting,
    /// Serveur enregistre (`server_id`).
    Ready,
    /// Expire sans utilisation, ou utilise sans aboutir dans les 10 minutes
    /// qui suivent l'expiration.
    Expired,
}

/// Reponse de `GET /api/servers/join-tokens/{id}` (jamais le jeton).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct JoinTokenStatus {
    pub status: JoinTokenState,
    /// Serveur cree, quand `status` vaut `ready`.
    pub server_id: Option<String>,
    /// RFC 3339.
    pub expires_at: String,
}

/// Cree un jeton de jonction a usage unique, valable 1 heure (proprietaire,
/// confirmation renforcee) ; la commande n'est renvoyee qu'ici.
#[utoipa::path(
    post,
    path = "/api/servers/join-tokens",
    tag = "servers",
    request_body = NewJoinToken,
    params(
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 201, description = "Jeton cree", body = CreatedJoinToken),
        (status = 401, description = "`invalid_credentials` (mot de passe incorrect), `second_factor_required` (code du second facteur absent) ou `invalid_code`"),
        (status = 403, description = "Pas proprietaire, ou jeton CSRF absent ou invalide"),
        (status = 409, description = "`link_not_reachable` (lien agent en boucle locale), `public_ip_unknown` (IP publique inconnue ou inutilisable : boucle locale, non specifiee, diffusion, multicast, lien-local), `public_ip_not_ipv4` (IP publique IPv6 : l'acces direct du panneau n'ecoute qu'en IPv4), `link_family_mismatch` (le lien n'ecoute pas en IPv4), `too_many_pending` (10 jetons en attente au plus), `name_taken` (nom deja pris), `second_factor_unavailable`"),
        (status = 422, description = "Nom ou mot de passe invalide, ou nom reserve"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn create_join_token() {}

/// Etat d'un jeton de jonction (proprietaire).
#[utoipa::path(
    get,
    path = "/api/servers/join-tokens/{id}",
    tag = "servers",
    params(("id" = String, Path, description = "Identifiant du jeton")),
    responses(
        (status = 200, description = "Etat du jeton", body = JoinTokenStatus),
        (status = 403, description = "Pas proprietaire"),
        (status = 404, description = "Jeton introuvable"),
    )
)]
#[allow(dead_code)]
pub fn get_join_token() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_debug_hide_secrets() {
        let body: NewJoinToken = serde_json::from_str(
            r#"{"name":"web-1","password":"test-password-value","code":"123456"}"#,
        )
        .unwrap();
        let dbg = format!("{body:?}");
        assert!(!dbg.contains("test-password-value") && !dbg.contains("123456"));
        assert!(
            serde_json::from_str::<NewJoinToken>(r#"{"name":"a","password":"p","x":1}"#).is_err()
        );
        let created = CreatedJoinToken {
            id: "i".into(),
            command: Zeroizing::new("curl … --join cj1_SECRET".into()),
            join: Zeroizing::new("cj1_SECRET".into()),
            expires_at: "t".into(),
        };
        assert!(!format!("{created:?}").contains("SECRET"));
    }

    #[test]
    fn states_are_lowercase() {
        assert_eq!(
            serde_json::to_string(&JoinTokenState::Connecting).unwrap(),
            "\"connecting\""
        );
    }
}
