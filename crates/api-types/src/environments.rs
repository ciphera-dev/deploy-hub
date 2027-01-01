//! Environnements d'un projet : `/api/projects/{id}/environments`.
//!
//! Chaque environnement a son serveur, sa branche (projet Git ; production
//! suit la branche des reglages Git du projet), ses domaines et ses
//! variables. `{env}` est le nom de l'environnement.

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use zeroize::Zeroizing;

use crate::deployments::DeploymentStatus;
use crate::projects::ProjectStatus;

/// Serveur d'un environnement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct EnvironmentServer {
    pub id: String,
    pub name: String,
    /// Agent du serveur connecte au plan de controle.
    pub online: bool,
    /// En drainage : ne recoit plus de nouvel environnement, ceux qui y
    /// sont deja places continuent d'etre deployes.
    pub draining: bool,
    /// Revoque : plus aucun deploiement n'y part.
    pub revoked: bool,
}

/// Deplacement en cours d'un environnement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MoveView {
    /// Serveur quitte (il sert encore jusqu'a la fin du deplacement).
    pub from: EnvironmentServer,
    /// RFC 3339.
    pub started_at: String,
    /// Un deploiement a reussi sur le nouveau serveur depuis le debut du
    /// deplacement : il peut etre termine.
    pub ready_to_finish: bool,
}

/// Environnement d'un projet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct EnvironmentView {
    pub id: String,
    pub name: String,
    /// Serveur ou partent ses deploiements ; `null` si aucun serveur n'a
    /// encore pu lui etre attribue (instance sans serveur local) : il
    /// compte tout de meme dans le plafond de 10 environnements.
    pub server: Option<EnvironmentServer>,
    /// Branche suivie ; `null` pour production (branche des reglages Git
    /// du projet) et pour un projet image.
    pub branch: Option<String>,
    pub moving: Option<MoveView>,
    /// Nombre de domaines (domaine genere compris).
    pub domains: u32,
    pub status: ProjectStatus,
    /// Date du dernier deploiement (RFC 3339), absente s'il n'y en a aucun.
    pub last_deployment_at: Option<String>,
    /// Noms des serveurs ou des volumes de cet environnement sont restes
    /// (deplacement termine sans purge).
    pub volumes_left_on: Vec<String>,
}

/// Corps de `POST /api/projects/{id}/environments`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewEnvironmentBody {
    /// `^[a-z0-9][a-z0-9-]{0,62}$`, autre que `production`.
    pub name: String,
    /// Serveur ni revoque ni en drainage.
    pub server_id: String,
    /// Obligatoire pour un projet Git (unique dans le projet, differente de
    /// la branche de production), interdite pour un projet image.
    #[serde(default)]
    pub branch: Option<String>,
    /// Nom de l'environnement du projet dont services et variables sont
    /// copies (defaut : `production`).
    #[serde(default)]
    pub copy_from: Option<String>,
    /// Copier aussi les secrets (rechiffres pour le nouvel environnement) ;
    /// demande le droit d'administration des variables (admin,
    /// proprietaire), operation auditee. Sinon les secrets sont « a
    /// fournir ».
    #[serde(default)]
    pub copy_secrets: bool,
}

/// Reponse de `POST /api/projects/{id}/environments`.
#[derive(Debug, Serialize, ToSchema)]
pub struct EnvironmentCreated {
    pub environment: EnvironmentView,
    /// Cles des secrets non copies, a fournir (triees). Jamais de valeur.
    pub secrets_to_provide: Vec<String>,
    /// Cles des variables gerees par une base reliee a l'environnement
    /// source, jamais copiees (triees) : reliez une base a ce nouvel
    /// environnement pour les obtenir.
    pub not_copied_managed: Vec<String>,
}

/// Corps de `PATCH /api/projects/{id}/environments/{env}`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateEnvironmentBody {
    /// Nouvelle branche suivie (unique dans le projet).
    pub branch: String,
}

/// Environnements du projet, du plus ancien au plus recent (viewer et
/// plus).
#[utoipa::path(
    get,
    path = "/api/projects/{id}/environments",
    tag = "projects",
    params(("id" = String, Path, description = "Identifiant du projet")),
    responses(
        (status = 200, description = "Environnements", body = Vec<EnvironmentView>),
        (status = 401, description = "Pas de session"),
        (status = 403, description = "Role insuffisant"),
        (status = 404, description = "Projet introuvable"),
    )
)]
#[allow(dead_code)]
pub fn list_environments() {}

/// Cree un environnement sur le serveur choisi (developer et plus ;
/// `copy_secrets` : admin et proprietaire). Services et variables publiques
/// sont copies depuis `copy_from` ; un domaine genere lui est donne avec
/// l'IP publique de son serveur. Audit `environment.create` (nombre de
/// secrets copies, jamais de cle ni de valeur).
#[utoipa::path(
    post,
    path = "/api/projects/{id}/environments",
    tag = "projects",
    request_body = NewEnvironmentBody,
    params(
        ("id" = String, Path, description = "Identifiant du projet"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 201, description = "Environnement cree", body = EnvironmentCreated),
        (status = 403, description = "Role insuffisant, jeton CSRF absent ou invalide, ou `copy_secrets_forbidden` : copier les secrets demande le droit d'administration des variables"),
        (status = 404, description = "Projet introuvable"),
        (status = 409, description = "`name_taken`, `too_many_environments` (10 au plus), `branch_in_use`, `server_draining`, `server_revoked`"),
        (status = 422, description = "`invalid_name`, `invalid_branch`, `unknown_server`, `unknown_copy_source`, `validation_failed` (plafond des variables du projet depasse)"),
    )
)]
#[allow(dead_code)]
pub fn create_environment() {}

/// Change la branche suivie par un environnement (developer et plus).
/// Production suit la branche des reglages Git du projet. Audit
/// `environment.update`.
#[utoipa::path(
    patch,
    path = "/api/projects/{id}/environments/{env}",
    tag = "projects",
    request_body = UpdateEnvironmentBody,
    params(
        ("id" = String, Path, description = "Identifiant du projet"),
        ("env" = String, Path, description = "Nom de l'environnement"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 200, description = "Environnement modifie", body = EnvironmentView),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Projet ou environnement introuvable"),
        (status = 409, description = "`production_branch_in_git_settings`, `branch_in_use`"),
        (status = 422, description = "`invalid_branch` (ou projet image, sans branche)"),
    )
)]
#[allow(dead_code)]
pub fn update_environment() {}

/// Corps de `POST /api/projects/{id}/environments/{env}/move`
/// (confirmation renforcee).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveEnvironmentBody {
    /// Serveur de destination : connu, ni revoque ni en drainage, en ligne,
    /// autre que le serveur actuel.
    pub server_id: String,
    /// Mot de passe du compte (re-authentification).
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Zeroizing<String>,
    /// Code du second facteur : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for MoveEnvironmentBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MoveEnvironmentBody")
            .field("server_id", &self.server_id)
            .field("password", &"<masque>")
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Corps de `POST /api/projects/{id}/environments/{env}/move/finish` et de
/// `DELETE /api/projects/{id}/environments/{env}` (confirmation
/// renforcee).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveEnvironmentBody {
    /// Supprimer aussi les volumes de l'environnement sur le serveur quitte
    /// (definitif). `false` (defaut) : ils restent, signales dans
    /// `volumes_left_on`.
    #[serde(default)]
    pub purge_volumes: bool,
    /// Mot de passe du compte (re-authentification).
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Zeroizing<String>,
    /// Code du second facteur : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for RemoveEnvironmentBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoveEnvironmentBody")
            .field("purge_volumes", &self.purge_volumes)
            .field("password", &"<masque>")
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Corps de `DELETE /api/projects/{id}/environments/{env}/move`
/// (confirmation renforcee).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CancelMoveBody {
    /// Mot de passe du compte (re-authentification).
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Zeroizing<String>,
    /// Code du second facteur : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for CancelMoveBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelMoveBody")
            .field("password", &"<masque>")
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Demarre le deplacement de l'environnement vers un autre serveur
/// (administrateur et proprietaire, confirmation renforcee) : un
/// deploiement est mis en file sur le nouveau serveur ; l'ancien sert
/// jusqu'a la fin du deplacement. Audit `environment.move.start`.
#[utoipa::path(
    post,
    path = "/api/projects/{id}/environments/{env}/move",
    tag = "projects",
    request_body = MoveEnvironmentBody,
    params(
        ("id" = String, Path, description = "Identifiant du projet"),
        ("env" = String, Path, description = "Nom de l'environnement"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Deplacement demarre", body = EnvironmentView),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Projet ou environnement introuvable"),
        (status = 409, description = "`move_in_progress`, `same_server`, `deployment_in_progress`, `removal_pending` (retrait de l'environnement pas encore confirme par ce serveur), `server_offline`, `server_draining`, `server_revoked`, `environment_has_database` (environnement relie a une base, a delier d'abord), `second_factor_unavailable`"),
        (status = 422, description = "`unknown_server`, mot de passe absent ou corps invalide"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn move_environment() {}

/// Termine le deplacement (administrateur et proprietaire, confirmation
/// renforcee), une fois un deploiement reussi sur le nouveau serveur :
/// l'environnement est retire de l'ancien serveur (volumes seulement avec
/// `purge_volumes`), son domaine genere recree avec l'IP du nouveau.
/// Audit `environment.move.finish`.
#[utoipa::path(
    post,
    path = "/api/projects/{id}/environments/{env}/move/finish",
    tag = "projects",
    request_body = RemoveEnvironmentBody,
    params(
        ("id" = String, Path, description = "Identifiant du projet"),
        ("env" = String, Path, description = "Nom de l'environnement"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 204, description = "Deplacement termine"),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Projet ou environnement introuvable"),
        (status = 409, description = "`not_moving`, `move_not_ready` (aucun deploiement reussi sur le nouveau serveur depuis le debut du deplacement), `second_factor_unavailable`"),
        (status = 422, description = "Mot de passe absent ou corps invalide"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn finish_environment_move() {}

/// Annule le deplacement (administrateur et proprietaire, confirmation
/// renforcee) : l'environnement revient sur son ancien serveur, ce qui a
/// ete deploye sur le nouveau en est retire (volumes gardes). Audit
/// `environment.move.cancel`.
#[utoipa::path(
    delete,
    path = "/api/projects/{id}/environments/{env}/move",
    tag = "projects",
    request_body = CancelMoveBody,
    params(
        ("id" = String, Path, description = "Identifiant du projet"),
        ("env" = String, Path, description = "Nom de l'environnement"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 204, description = "Deplacement annule"),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Projet ou environnement introuvable"),
        (status = 409, description = "`not_moving`, `deployment_in_progress`, `second_factor_unavailable`"),
        (status = 422, description = "Mot de passe absent ou corps invalide"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn cancel_environment_move() {}

/// Supprime un environnement autre que production (administrateur et
/// proprietaire, confirmation renforcee) : retire de chaque serveur ou il a
/// tourne (volumes seulement avec `purge_volumes`), domaines, services,
/// variables, deploiements et deploy hooks supprimes. Audit `environment.delete`
/// (identifiants et noms des deploy hooks supprimes, jamais leur secret).
#[utoipa::path(
    delete,
    path = "/api/projects/{id}/environments/{env}",
    tag = "projects",
    request_body = RemoveEnvironmentBody,
    params(
        ("id" = String, Path, description = "Identifiant du projet"),
        ("env" = String, Path, description = "Nom de l'environnement"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 204, description = "Environnement supprime"),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Projet ou environnement introuvable"),
        (status = 409, description = "`production_environment`, `deployment_in_progress`, `op_pending` (operation en cours sur une base reliee), `second_factor_unavailable`"),
        (status = 422, description = "Mot de passe absent ou corps invalide"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn delete_environment() {}

/// Ou vise le DNS d'un domaine pendant un deplacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MoveDns {
    /// Chaque adresse est celle du nouveau serveur.
    New,
    /// Au moins une adresse est encore celle de l'ancien serveur (les
    /// autres, s'il y en a, sont celles du nouveau).
    Old,
    /// Aucune adresse, ou une adresse qui n'est ni a l'un ni a l'autre.
    Elsewhere,
    /// Resolution impossible pour le moment, ou IP du nouveau serveur
    /// inconnue.
    Unknown,
}

/// Domaine d'un environnement en cours de deplacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MoveDomain {
    pub host: String,
    /// Domaine genere : il garde l'IP de l'ancien serveur et sera recree
    /// avec celle du nouveau a la fin du deplacement (pas de resolution).
    pub generated: bool,
    /// Cible du DNS au moment de la requete ; absente pour un domaine
    /// genere.
    pub dns: Option<MoveDns>,
}

/// Dernier deploiement fait sur le nouveau serveur depuis le debut du
/// deplacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MoveDeployment {
    pub id: String,
    /// Numero lisible (`#42`).
    pub number: i64,
    pub status: DeploymentStatus,
}

/// Reponse de `GET /api/projects/{id}/environments/{env}/move`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct MoveStatus {
    /// Absent si aucun deploiement n'a encore ete enregistre sur le
    /// nouveau serveur depuis le debut du deplacement.
    pub deployment: Option<MoveDeployment>,
    /// Domaines de l'environnement, generes d'abord puis par nom d'hote.
    pub domains: Vec<MoveDomain>,
}

/// Etat d'un deplacement en cours (viewer et plus) : dernier deploiement
/// sur le nouveau serveur et, pour chaque domaine, ou vise son DNS (ancien
/// ou nouveau serveur), resolu au moment de la requete ou repris d'une
/// resolution de moins de 10 s. Au-dela des plafonds de resolution (par
/// requete et pour tout le serveur), un domaine est rendu `unknown`.
#[utoipa::path(
    get,
    path = "/api/projects/{id}/environments/{env}/move",
    tag = "projects",
    params(
        ("id" = String, Path, description = "Identifiant du projet"),
        ("env" = String, Path, description = "Nom de l'environnement"),
    ),
    responses(
        (status = 200, description = "Etat du deplacement", body = MoveStatus),
        (status = 401, description = "Pas de session"),
        (status = 403, description = "Role insuffisant"),
        (status = 404, description = "Projet ou environnement introuvable"),
        (status = 409, description = "`not_moving`"),
    )
)]
#[allow(dead_code)]
pub fn environment_move_status() {}
