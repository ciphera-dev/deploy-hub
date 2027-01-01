//! Serveurs : liste, detail, renommage, drainage, revocation
//! (`/api/servers…`), jetons de jonction des serveurs distants
//! (`/api/servers/join-tokens…`, proprietaire seulement) et cles SSH
//! publiques (`/api/ssh-keys…`, `/api/servers/{id}/ssh-keys`).

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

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
    /// Etat du dernier depot de cles SSH (`null` : aucun). `refused`,
    /// `failed` ou `no_reply` : le noeud peut garder des cles retirees du
    /// panneau (avec un acces root) ; a presenter comme desynchronise.
    pub ssh_keys_status: Option<ServerOpStatus>,
    /// Une cle que portait ce serveur a ete supprimee depuis le dernier depot
    /// reussi : elle reste dans son `authorized_keys` tant que la liste n'y
    /// est pas redeposee (`PUT /api/servers/{id}/ssh-keys`).
    pub ssh_keys_resync: bool,
    /// IPv4 publique que le DNS des domaines de ses environnements doit
    /// viser (`null` : inconnue). Serveur local : `CIPHERA_PUBLIC_IP`.
    /// Serveur distant : proposee a l'enrolement (adresse vue sur le lien,
    /// si elle est publique), puis fixee par un administrateur.
    pub public_ipv4: Option<String>,
    /// IPv6 publique (`null` : inconnue). Serveur local :
    /// `CIPHERA_PUBLIC_IP6`.
    pub public_ipv6: Option<String>,
    /// Environnements places sur ce serveur ou qui le quittent (deplacement
    /// en cours) : tant qu'il en reste, il ne se revoque pas.
    pub environments: u32,
    /// Bases de donnees placees sur ce serveur : tant qu'il en reste, il ne
    /// se revoque pas (`409 server_has_databases`).
    pub databases: u32,
}

/// Environnement place sur un serveur, ou qui le quitte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ServerEnvironment {
    pub project_id: String,
    /// Nom du projet.
    pub project: String,
    /// Nom de l'environnement.
    pub environment: String,
    /// En partance : deplacement en cours depuis ce serveur.
    pub moving: bool,
}

/// `Some(valeur)` pour un champ present, meme `null` (`Some(None)`) ; un
/// champ absent reste `None` (`#[serde(default)]`).
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Corps de `PATCH /api/servers/{id}` : au moins un champ. Changer une IP
/// publique demande la confirmation renforcee (`password`, plus `code` si le
/// compte a un second facteur) ; le nom et le drainage non.
#[derive(Deserialize, ToSchema)]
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
    /// IPv4 publique du serveur distant : adresse d'hote unicast globale
    /// (`ip_not_public` sinon) ; `null` l'efface, absente la laisse.
    /// Changee : domaine genere recree pour ses environnements. Le serveur
    /// local la prend dans sa configuration (`local_server`).
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, format = Ipv4)]
    pub public_ipv4: Option<Option<Ipv4Addr>>,
    /// IPv6 publique du serveur distant (`2000::/3`, ni 6to4 ni Teredo,
    /// jamais une IPv4 en `::ffff:`) ; `null` l'efface, absente la laisse.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, format = Ipv6)]
    pub public_ipv6: Option<Option<Ipv6Addr>>,
    /// Mot de passe du compte : exige quand `public_ipv4` ou `public_ipv6`
    /// est present (le changement redirige le domaine genere des
    /// environnements du serveur et la cible de leurs DNS).
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 1024)]
    pub password: Option<Zeroizing<String>>,
    /// Code du second facteur : exige avec `password` si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for UpdateServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateServer")
            .field("name", &self.name)
            .field("draining", &self.draining)
            .field("public_ipv4", &self.public_ipv4)
            .field("public_ipv6", &self.public_ipv6)
            .field("password", &self.password.as_ref().map(|_| "<masque>"))
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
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

/// Renomme un serveur distant, le met en drainage et/ou change ses IP
/// publiques (audite `server.rename`, `server.drain`, `server.undrain`,
/// `server.public_ip`).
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
        (status = 401, description = "Changement d'IP publique : `invalid_credentials`, `second_factor_required` ou `invalid_code` (echec audite `server.public_ip.failure`)"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Serveur introuvable"),
        (status = 409, description = "`local_server` (le serveur local ne se renomme ni ne se draine, et prend ses IP dans sa configuration), `server_revoked`, `name_taken`, `second_factor_unavailable` ; controles faits avant le mot de passe"),
        (status = 422, description = "`ip_not_public` (adresse privee, partagee, reservee, de transition 6to4 ou Teredo…), `password_required` (changement d'IP publique sans mot de passe), corps invalide ou vide, adresse illisible ou de la mauvaise famille, nom invalide ou reserve"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn update_server() {}

/// Revoque un serveur distant (proprietaire, confirmation renforcee) :
/// connexion de l'agent fermee tout de suite et refusee ensuite ; la ligne
/// est gardee (historique). Refuse tant qu'un environnement y est place ou
/// le quitte. Audite `server.revoke`.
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
        (status = 409, description = "`local_server` (le serveur local ne se revoque pas), `server_revoked` (deja revoque), `server_has_environments` (environnements a deplacer ou supprimer d'abord, nommes dans le message), `server_has_databases` (bases a supprimer d'abord, nommees dans le message), `second_factor_unavailable`"),
        (status = 422, description = "Mot de passe absent ou corps invalide"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn revoke_server() {}

/// Environnements places sur le serveur ou qui le quittent (deplacement en
/// cours), par projet puis par nom.
#[utoipa::path(
    get,
    path = "/api/servers/{id}/environments",
    tag = "servers",
    params(("id" = String, Path, description = "Identifiant du serveur")),
    responses(
        (status = 200, description = "Environnements", body = Vec<ServerEnvironment>),
        (status = 403, description = "Role insuffisant"),
        (status = 404, description = "Serveur introuvable"),
    )
)]
#[allow(dead_code)]
pub fn list_server_environments() {}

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

/// Reponse de la creation : la chaine de jonction (qui contient le jeton)
/// n'est montree qu'ici, une seule fois, a cote de la commande.
#[derive(Serialize, ToSchema)]
pub struct CreatedJoinToken {
    /// Identifiant du jeton (suivi de l'etat, jamais le jeton).
    pub id: String,
    /// Commande a lancer en root sur le serveur a ajouter. Sans le jeton :
    /// `install.sh --join-prompt` demande la chaine `join` sur le terminal.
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
        (status = 409, description = "`link_not_reachable` (lien agent en boucle locale), `public_ip_unknown` (IP publique inconnue ou inutilisable : boucle locale, non specifiee, diffusion, multicast, lien-local), `public_ip_not_ipv4` (IP publique IPv6 : l'acces direct du panneau n'ecoute qu'en IPv4), `link_family_mismatch` (le lien n'ecoute pas en IPv4), `too_many_pending` (10 jetons en attente au plus), `name_taken` (nom deja pris), `ops_signer_unavailable` (cle de signature des ordres indisponible : aucun serveur ne peut etre ajoute ; controle fait avant le mot de passe), `second_factor_unavailable`"),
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

/// Genre d'action serveur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerOpKind {
    /// Redemarrage du serveur.
    Reboot,
    /// Mise a jour du systeme (apt ou dnf).
    SystemUpdate,
    /// Mise a jour de l'agent vers `version`.
    AgentUpdate,
    /// Cles SSH deposees (route `/api/servers/{id}/ssh-keys`, pas ici).
    SshKeys,
    /// Nouveau mot de passe root (proprietaire).
    ResetRootPassword,
    /// Renouvellement du certificat de l'agent (fait par le panneau).
    RenewCert,
}

/// Etat d'une action serveur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServerOpStatus {
    /// Envoyee, en attente de l'issue.
    Sent,
    Done,
    /// Refusee par le serveur (politique du noeud, action non prise en
    /// charge).
    Refused,
    Failed,
    /// Aucune reponse du serveur dans le delai (35 min).
    NoReply,
}

/// Corps de `POST /api/servers/{id}/ops` (confirmation renforcee).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewServerOp {
    /// `reboot`, `system_update`, `agent_update` ou `renew_cert` (role
    /// Admin sur les serveurs) ; `reset_root_password` (proprietaire).
    /// `ssh_keys` est refuse ici (route des cles SSH).
    pub kind: ServerOpKind,
    /// Version visee, exigee par `agent_update` seulement : `vX.Y.Z`.
    #[serde(default)]
    #[schema(max_length = 32, pattern = r"^v[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}$")]
    pub version: Option<String>,
    /// Mot de passe du compte (re-authentification).
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Zeroizing<String>,
    /// Code du second facteur : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for NewServerOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewServerOp")
            .field("kind", &self.kind)
            .field("version", &self.version)
            .field("password", &"<masque>")
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Reponse 202 : action enregistree et envoyee.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CreatedServerOp {
    pub op_id: String,
}

/// Action serveur et son issue.
#[derive(Serialize, ToSchema)]
pub struct ServerOperation {
    pub id: String,
    pub server_id: String,
    pub kind: ServerOpKind,
    pub status: ServerOpStatus,
    /// Motif d'un refus ou d'un echec, ou precision sur l'issue (texte du
    /// serveur ou du panneau, a afficher comme du texte ; jamais de mot de
    /// passe).
    pub detail: Option<String>,
    /// Version visee (`agent_update`).
    pub version: Option<String>,
    /// Compte qui a demande l'action (`null` s'il a ete supprime).
    pub actor_id: Option<String>,
    /// RFC 3339.
    pub created_at: String,
    /// RFC 3339, une fois l'action conclue.
    pub finished_at: Option<String>,
    /// `true` : issue **rapportee par le serveur** (son agent), sans preuve
    /// que l'assistant root l'a produite ; a presenter comme telle. `false` :
    /// action en cours, sans reponse, ou conclue par le panneau
    /// (`renew_cert`, ordre non transmis).
    pub reported_by_server: bool,
    /// Nouveau mot de passe root : rendu une seule fois, au seul compte qui
    /// a demande l'action, par `GET /api/servers/{id}/ops/{opId}` ; `null`
    /// ensuite et pour tout autre compte. Jamais garde en base.
    #[schema(value_type = Option<String>, format = Password)]
    pub root_password: Option<Zeroizing<String>>,
}

impl fmt::Debug for ServerOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerOperation")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("status", &self.status)
            .field(
                "root_password",
                &self.root_password.as_ref().map(|_| "<masque>"),
            )
            .finish_non_exhaustive()
    }
}

/// Demande une action serveur (confirmation renforcee ; audite
/// `server.op.<kind>`). Ordre signe par le panneau au moment de l'envoi ;
/// une seule action en cours par serveur.
#[utoipa::path(
    post,
    path = "/api/servers/{id}/ops",
    tag = "servers",
    request_body = NewServerOp,
    params(
        ("id" = String, Path, description = "Identifiant du serveur"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Action envoyee (suivre `GET …/ops/{opId}`)", body = CreatedServerOp),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Role insuffisant (`reset_root_password` : proprietaire seulement), ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Serveur introuvable"),
        (status = 409, description = "`agent_offline`, `agent_outdated` (agent a mettre a jour), `op_in_progress` (une action a la fois par serveur), `already_on_version` (agent deja dans la version demandee), `local_server` (pas d'actions root sur le serveur du panneau), `server_revoked`, `ops_signer_unavailable` (cle de signature des ordres indisponible), `renewal_unavailable`, `agent_certificate_unknown`, `agent_busy`, `second_factor_unavailable`"),
        (status = 422, description = "Corps invalide, genre inconnu ou `ssh_keys`, version absente ou malformee"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn start_server_op() {}

/// Historique des actions d'un serveur (50 dernieres, la plus recente
/// d'abord ; jamais de mot de passe).
#[utoipa::path(
    get,
    path = "/api/servers/{id}/ops",
    tag = "servers",
    params(("id" = String, Path, description = "Identifiant du serveur")),
    responses(
        (status = 200, description = "Actions", body = Vec<ServerOperation>),
        (status = 403, description = "Role insuffisant"),
        (status = 404, description = "Serveur introuvable"),
    )
)]
#[allow(dead_code)]
pub fn list_server_ops() {}

/// Une action et son issue (`Cache-Control: no-store`) ; le mot de passe
/// root n'est rendu qu'ici, une fois, au compte qui l'a demande.
#[utoipa::path(
    get,
    path = "/api/servers/{id}/ops/{opId}",
    tag = "servers",
    params(
        ("id" = String, Path, description = "Identifiant du serveur"),
        ("opId" = String, Path, description = "Identifiant de l'action"),
    ),
    responses(
        (status = 200, description = "Action", body = ServerOperation),
        (status = 403, description = "Role insuffisant"),
        (status = 404, description = "Serveur ou action introuvable"),
    )
)]
#[allow(dead_code)]
pub fn get_server_op() {}

/// Cle publique SSH de l'instance (jamais de cle privee). Deposee par le
/// panneau dans un bloc delimite de `/root/.ssh/authorized_keys` des
/// serveurs choisis, pour l'acces de secours de l'administrateur ; Ciphera
/// ne se connecte jamais en SSH.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SshKey {
    pub id: String,
    /// Nom donne par l'utilisateur (1 a 64 caracteres, sans caractere de
    /// controle ni invisible) : a afficher comme du texte.
    pub name: String,
    /// Type de cle : `ssh-ed25519`, `ecdsa-sha2-nistp256/384/521` ou
    /// `ssh-rsa`.
    pub key_type: String,
    /// Ligne OpenSSH `<type> <base64> [commentaire]`, telle que deposee.
    pub public_key: String,
    /// Empreinte SHA-256 au format OpenSSH (`SHA256:` + base64 sans `=`),
    /// comme `ssh-keygen -lf`.
    pub fingerprint: String,
    /// Compte qui l'a ajoutee (`null` s'il a ete supprime).
    pub created_by: Option<String>,
    /// RFC 3339.
    pub created_at: String,
    /// Serveurs sur lesquels elle est deposee (non revoques).
    pub server_ids: Vec<String>,
}

/// Corps de `POST /api/ssh-keys`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewSshKey {
    /// 1 a 64 caracteres (espaces de bord retires), sans caractere de
    /// controle ni invisible.
    #[schema(max_length = 64)]
    pub name: String,
    /// Une seule ligne OpenSSH, sans option avant le type, au plus 1024
    /// octets (espaces et retour a la ligne de bord retires). Une cle
    /// privee (`-----BEGIN…`) est refusee sans etre recopiee.
    #[schema(max_length = 1024)]
    pub public_key: String,
}

impl fmt::Debug for NewSshKey {
    // Une cle privee collee par erreur ne doit jamais apparaitre dans un
    // journal : seule sa longueur est montree.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSshKey")
            .field("name", &self.name)
            .field("public_key_len", &self.public_key.len())
            .finish()
    }
}

/// Corps de `DELETE /api/ssh-keys/{id}` (confirmation renforcee).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteSshKey {
    /// Mot de passe du compte (re-authentification).
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Zeroizing<String>,
    /// Code du second facteur : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for DeleteSshKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteSshKey")
            .field("password", &"<masque>")
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Reponse de `DELETE /api/ssh-keys/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeletedSshKey {
    /// Serveurs (non revoques) qui portaient la cle, lus avant la
    /// suppression : la cle reste dans leur `authorized_keys` tant qu'on
    /// n'y redepose pas la liste (`PUT /api/servers/{id}/ssh-keys`).
    pub resync_server_ids: Vec<String>,
}

/// Corps de `PUT /api/servers/{id}/ssh-keys` (proprietaire, confirmation
/// renforcee) : la liste complete des cles du serveur.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AssignSshKeys {
    /// Cles de l'instance a deposer (au plus 20, doublons ignores ; vide :
    /// retire toutes les cles deposees par Ciphera).
    pub key_ids: Vec<String>,
    /// Mot de passe du compte (re-authentification).
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Zeroizing<String>,
    /// Code du second facteur : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for AssignSshKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssignSshKeys")
            .field("key_ids", &self.key_ids)
            .field("password", &"<masque>")
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Cles SSH de l'instance (au plus 50), de la plus ancienne a la plus
/// recente.
#[utoipa::path(
    get,
    path = "/api/ssh-keys",
    tag = "servers",
    responses(
        (status = 200, description = "Cles", body = Vec<SshKey>),
        (status = 403, description = "Role insuffisant"),
    )
)]
#[allow(dead_code)]
pub fn list_ssh_keys() {}

/// Ajoute une cle publique (audite `ssh_key.create`).
#[utoipa::path(
    post,
    path = "/api/ssh-keys",
    tag = "servers",
    request_body = NewSshKey,
    params(("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)")),
    responses(
        (status = 201, description = "Cle ajoutee", body = SshKey),
        (status = 400, description = "`invalid_key` (format, options, type, taille RSA), `key_too_long` (plus de 1024 octets), `private_key` (cle privee collee par erreur, jamais recopiee)"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 409, description = "`duplicate_key` (meme empreinte), `too_many_keys` (50 par instance)"),
        (status = 422, description = "Corps invalide ou nom refuse"),
    )
)]
#[allow(dead_code)]
pub fn create_ssh_key() {}

/// Supprime une cle (confirmation renforcee ; audite `ssh_key.delete`) et
/// rend les serveurs a resynchroniser. Aucun ordre n'est envoye.
#[utoipa::path(
    delete,
    path = "/api/ssh-keys/{id}",
    tag = "servers",
    request_body = DeleteSshKey,
    params(
        ("id" = String, Path, description = "Identifiant de la cle"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 200, description = "Cle supprimee", body = DeletedSshKey),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Cle introuvable"),
        (status = 409, description = "`second_factor_unavailable`"),
        (status = 422, description = "Corps invalide"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn delete_ssh_key() {}

/// Remplace les cles deposees sur un serveur et envoie l'ordre signe
/// `SetSshKeys` (proprietaire, confirmation renforcee ; audite
/// `server.ssh_keys.assign` et `server.op.ssh_keys`). Association et action
/// enregistrees ensemble ; ordre non transmis : association precedente
/// remise, action `failed`.
#[utoipa::path(
    put,
    path = "/api/servers/{id}/ssh-keys",
    tag = "servers",
    request_body = AssignSshKeys,
    params(
        ("id" = String, Path, description = "Identifiant du serveur"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Cles enregistrees, ordre envoye (suivre `GET /api/servers/{id}/ops/{opId}`)", body = CreatedServerOp),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Pas proprietaire, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Serveur introuvable"),
        (status = 409, description = "`op_in_progress` (une action a la fois par serveur ; rien n'est enregistre), `agent_offline`, `agent_outdated`, `agent_busy`, `local_server`, `server_revoked`, `ops_signer_unavailable`, `second_factor_unavailable`"),
        (status = 422, description = "Corps invalide, `too_many_keys` (20 par serveur), `unknown_key`"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn assign_server_ssh_keys() {}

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
    /// toujours rendu (sans cle, l'enrolement repond 503) ; `ciphera-agent
    /// join` refuse une reponse qui ne l'a pas ; un agent anterieur
    /// l'ignore.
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
        (status = 503, description = "`enroll_unavailable` : cle de signature des ordres indisponible (rendu avant toute lecture du jeton, la meme reponse pour tout jeton) ou lien agent injoignable sur cette instance"),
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
    fn server_op_bodies_hide_secrets() {
        let body: NewServerOp = serde_json::from_str(
            r#"{"kind":"reset_root_password","password":"test-password-value","code":"123456"}"#,
        )
        .unwrap();
        assert_eq!(body.kind, ServerOpKind::ResetRootPassword);
        let dbg = format!("{body:?}");
        assert!(!dbg.contains("test-password-value") && !dbg.contains("123456"));
        assert!(
            serde_json::from_str::<NewServerOp>(r#"{"kind":"reboot","password":"p","cmd":"x"}"#)
                .is_err()
        );
        assert!(serde_json::from_str::<NewServerOp>(r#"{"kind":"shell","password":"p"}"#).is_err());
        let op = ServerOperation {
            id: "i".into(),
            server_id: "s".into(),
            kind: ServerOpKind::ResetRootPassword,
            status: ServerOpStatus::NoReply,
            detail: None,
            version: None,
            actor_id: None,
            created_at: "t".into(),
            finished_at: None,
            reported_by_server: false,
            root_password: Some(Zeroizing::new("ROOTSECRET".into())),
        };
        assert!(!format!("{op:?}").contains("ROOTSECRET"));
        let json = serde_json::to_value(&op).unwrap();
        assert_eq!(json["status"], "no_reply");
        assert_eq!(json["kind"], "reset_root_password");
    }

    #[test]
    fn states_are_lowercase() {
        assert_eq!(
            serde_json::to_string(&JoinTokenState::Connecting).unwrap(),
            "\"connecting\""
        );
    }
}
