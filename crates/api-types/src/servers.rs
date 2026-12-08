//! Serveurs : liste, detail, renommage, drainage, revocation
//! (`/api/servers…`) et jetons de jonction des serveurs distants
//! (`/api/servers/join-tokens…`, proprietaire seulement).

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use zeroize::Zeroizing;

/// Type de serveur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServerKind {
    /// Machine du plan de controle (agent local, nom `local`).
    Local,
    /// Serveur ajoute par jeton de jonction.
    Remote,
}

/// Role du serveur, fixe a l'enregistrement (jamais declare par l'agent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServerRole {
    /// Machine du plan de controle.
    Control,
    /// Noeud ajoute.
    Node,
}

/// Etat d'un serveur, dans cet ordre de priorite : revoque, en drainage,
/// en ligne, hors ligne.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServerStatus {
    /// Agent connecte au lien en ce moment.
    Online,
    /// Agent non connecte.
    Offline,
    /// Plus choisi pour les nouveaux deploiements (voir `online` pour la
    /// connexion).
    Draining,
    /// Revoque : connexion refusee, ligne gardee pour l'historique.
    Revoked,
}

/// Serveur. `hostname`, `os`, `kernel`, `arch` et `agent_version` sont
/// **declares par l'agent** (non fiables, a afficher comme du texte, jamais
/// a utiliser pour une decision) et peuvent manquer (`null`) : agent jamais
/// connecte, ou en version 6 du protocole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Server {
    pub id: String,
    /// Nom donne dans le panneau (celui a afficher).
    pub name: String,
    pub kind: ServerKind,
    pub role: ServerRole,
    pub status: ServerStatus,
    /// Agent connecte au lien en ce moment (memoire du service, pas
    /// `last_seen_at`).
    pub online: bool,
    /// Adresse IP de la derniere connexion au lien, vue par le panneau
    /// (adresse du NAT le cas echeant ; `127.0.0.1` ou `::1` : le serveur
    /// local).
    pub address: Option<String>,
    /// Nom d'hote declare par l'agent.
    pub hostname: Option<String>,
    /// Systeme declare par l'agent.
    pub os: Option<String>,
    /// Noyau declare par l'agent.
    pub kernel: Option<String>,
    /// Architecture declaree par l'agent.
    pub arch: Option<String>,
    /// Version de l'agent declaree par l'agent.
    pub agent_version: Option<String>,
    /// Version du protocole negociee a la derniere connexion.
    pub proto_version: Option<u16>,
    /// Derniere connexion ou deconnexion observee (RFC 3339).
    pub last_seen_at: Option<String>,
    /// Enregistrement (RFC 3339).
    pub created_at: String,
    /// Exclu des nouveaux deploiements ; les deploiements en place restent.
    pub draining: bool,
    /// Revocation (RFC 3339), pour un serveur revoque.
    pub revoked_at: Option<String>,
    /// Fin de validite du certificat presente par l'agent sur sa connexion
    /// en cours (RFC 3339, millisecondes, comme les autres dates) ; `null`
    /// hors ligne.
    pub cert_expires_at: Option<String>,
    /// Cause du dernier refus de la connexion (version du protocole
    /// incompatible), tant que l'agent n'est pas en ligne.
    pub link_error: Option<String>,
    /// Agent en version du protocole plus ancienne que celle du plan de
    /// controle : a mettre a jour.
    pub outdated_agent: bool,
}

/// Corps de `PATCH /api/servers/{id}` : au moins un champ.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateServer {
    /// Nouveau nom : memes regles que pour un jeton de jonction (1 a 64
    /// caracteres parmi lettres ASCII, chiffres, `-`, `_` et `.` ; `local`
    /// reserve ; unique, sans tenir compte de la casse, parmi les serveurs
    /// distants non revoques et les jetons en attente).
    #[serde(default)]
    pub name: Option<String>,
    /// `true` : en drainage (plus choisi pour les nouveaux deploiements) ;
    /// `false` : de nouveau disponible.
    #[serde(default)]
    pub draining: Option<bool>,
}

/// Corps de `DELETE /api/servers/{id}` (confirmation renforcee).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeServer {
    /// Mot de passe du compte (re-authentification).
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Zeroizing<String>,
    /// Code du second facteur : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for RevokeServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevokeServer")
            .field("password", &"<masque>")
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Serveurs non revoques (le local d'abord, puis par date d'ajout), ou
/// seulement les revoques avec `?revoked=true` (du plus recent au plus
/// ancien). 500 au plus : au-dela, la liste est coupee et la reponse porte
/// `X-Truncated: true`.
#[utoipa::path(
    get,
    path = "/api/servers",
    tag = "servers",
    params(
        ("revoked" = Option<bool>, Query, description = "`true` : seulement les serveurs revoques, du plus recent au plus ancien"),
    ),
    responses(
        (status = 200, description = "Serveurs (500 au plus)", body = Vec<Server>,
            headers(("X-Truncated" = String, description = "`true` si la liste a ete coupee a 500 serveurs ; absent sinon"))),
        (status = 403, description = "Role insuffisant"),
        (status = 422, description = "Parametre invalide"),
    )
)]
#[allow(dead_code)]
pub fn list_servers() {}

/// Un serveur, revoque compris.
#[utoipa::path(
    get,
    path = "/api/servers/{id}",
    tag = "servers",
    params(("id" = String, Path, description = "Identifiant du serveur")),
    responses(
        (status = 200, description = "Serveur", body = Server),
        (status = 403, description = "Role insuffisant"),
        (status = 404, description = "Serveur introuvable"),
    )
)]
#[allow(dead_code)]
pub fn get_server() {}

/// Renomme un serveur distant et/ou le met en drainage (audite
/// `server.rename`, `server.drain`, `server.undrain`).
#[utoipa::path(
    patch,
    path = "/api/servers/{id}",
    tag = "servers",
    request_body = UpdateServer,
    params(
        ("id" = String, Path, description = "Identifiant du serveur"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 200, description = "Serveur modifie", body = Server),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Serveur introuvable"),
        (status = 409, description = "`local_server` (le serveur local ne se renomme ni ne se draine), `server_revoked`, `name_taken`"),
        (status = 422, description = "Corps invalide ou vide, nom invalide ou reserve"),
    )
)]
#[allow(dead_code)]
pub fn update_server() {}

/// Revoque un serveur distant (proprietaire, confirmation renforcee) :
/// connexion de l'agent fermee tout de suite et refusee ensuite ; la ligne
/// est gardee (historique). Audite `server.revoke`.
#[utoipa::path(
    delete,
    path = "/api/servers/{id}",
    tag = "servers",
    request_body = RevokeServer,
    params(
        ("id" = String, Path, description = "Identifiant du serveur"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 204, description = "Serveur revoque"),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Pas proprietaire, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Serveur introuvable"),
        (status = 409, description = "`local_server` (le serveur local ne se revoque pas), `server_revoked` (deja revoque), `second_factor_unavailable`"),
        (status = 422, description = "Mot de passe absent ou corps invalide"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn revoke_server() {}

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

/// Corps de `POST /v1/agents/enroll` (agent distant, sans session).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EnrollRequest {
    /// Jeton de jonction `cj_…` lu dans la chaine de jonction.
    #[schema(value_type = String, format = Password)]
    pub token: Zeroizing<String>,
    /// Demande de signature PEM (`CERTIFICATE REQUEST`, cle ECDSA P-256,
    /// au plus 4 Kio). Seule sa cle est reprise : l'identite du serveur
    /// vient du jeton.
    pub csr_pem: String,
}

impl fmt::Debug for EnrollRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnrollRequest")
            .field("token", &"<masque>")
            .field("csr_pem", &"<masque>")
            .finish()
    }
}

/// Reponse 202 : demande deposee au signataire, sonder a nouveau.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EnrollAccepted {
    /// Delai conseille avant le prochain appel (secondes).
    pub retry_after_secs: u32,
}

/// Reponse 200 : identite de l'agent enrole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EnrolledAgent {
    /// Identifiant du serveur (celui du jeton).
    pub server_id: String,
    /// Certificat client de l'agent (PEM), cle de la CSR.
    pub cert_pem: String,
    /// CA de confiance (PEM) : courante, puis suivante pendant une rotation.
    pub ca_pem: String,
    /// Adresse du lien agent (QUIC + mTLS) : `ipv4:port`.
    pub link_addr: String,
    /// Nom a verifier dans le certificat du lien.
    pub link_server_name: String,
    /// Cle publique de verification des actions serveur signees par le
    /// plan de controle (`ed25519 <base64 de 32 octets>`). `ciphera-agent
    /// join` l'ecrit en root dans `/etc/ciphera-nodeop/ops.pub` ; l'assistant
    /// root du noeud refuse toute action sans elle. Champ ajoute (v0.2),
    /// omis si la cle du plan de controle est indisponible ; un agent
    /// anterieur l'ignore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ops_public_key: Option<String>,
}

/// Enrolement d'un agent distant par jeton de jonction et CSR (publique :
/// appelee par l'agent du nouveau serveur, sans session).
#[utoipa::path(
    post,
    path = "/v1/agents/enroll",
    tag = "servers",
    request_body = EnrollRequest,
    responses(
        (status = 200, description = "Certificat emis", body = EnrolledAgent),
        (status = 202, description = "Demande deposee au signataire, reessayer (en-tete Retry-After)", body = EnrollAccepted),
        (status = 400, description = "`invalid_body` (corps illisible ou champ inconnu) ou `invalid_csr`"),
        (status = 403, description = "`enroll_refused` : jeton inconnu, expire, lie a une autre cle ou inutilisable (reponse identique)"),
        (status = 413, description = "Corps de plus de 8 Kio"),
        (status = 429, description = "Plus de 10 appels par minute depuis cette adresse, ou budget d'echecs de l'instance epuise (60 par minute) pour un jeton qui ne peut pas aboutir (en-tete Retry-After)"),
        (status = 503, description = "`enroll_unavailable` : lien agent injoignable sur cette instance"),
    )
)]
#[allow(dead_code)]
pub fn enroll_agent() {}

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
    fn enroll_request_hides_token_and_csr_and_refuses_unknown_fields() {
        let body: EnrollRequest = serde_json::from_str(
            r#"{"token":"cj_SECRETTOKEN","csr_pem":"-----BEGIN CERTIFICATE REQUEST-----"}"#,
        )
        .unwrap();
        let dbg = format!("{body:?}");
        assert!(!dbg.contains("SECRETTOKEN") && !dbg.contains("CERTIFICATE REQUEST"));
        assert!(
            serde_json::from_str::<EnrollRequest>(r#"{"token":"t","csr_pem":"c","server_id":"x"}"#)
                .is_err(),
            "l'identite ne se choisit pas dans le corps"
        );
    }

    #[test]
    fn server_bodies_refuse_unknown_fields_and_hide_secrets() {
        let body: RevokeServer =
            serde_json::from_str(r#"{"password":"test-password-value","code":"123456"}"#).unwrap();
        let dbg = format!("{body:?}");
        assert!(!dbg.contains("test-password-value") && !dbg.contains("123456"));
        assert!(serde_json::from_str::<RevokeServer>(r#"{"password":"p","force":true}"#).is_err());
        assert!(serde_json::from_str::<RevokeServer>("{}").is_err());
        let update: UpdateServer = serde_json::from_str(r#"{"draining":true}"#).unwrap();
        assert_eq!((update.name, update.draining), (None, Some(true)));
        assert!(
            serde_json::from_str::<UpdateServer>(r#"{"name":"a","role":"control"}"#).is_err(),
            "le role ne se change pas"
        );
        assert_eq!(
            serde_json::to_string(&ServerStatus::Draining).unwrap(),
            "\"draining\""
        );
    }

    #[test]
    fn states_are_lowercase() {
        assert_eq!(
            serde_json::to_string(&JoinTokenState::Connecting).unwrap(),
            "\"connecting\""
        );
    }
}
