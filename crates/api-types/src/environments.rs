//! Environnements d'un projet : `/api/projects/{id}/environments`.
//!
//! Chaque environnement a son serveur, sa branche (projet Git ; production
//! suit la branche des reglages Git du projet), ses domaines et ses
//! variables. `{env}` est le nom de l'environnement.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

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
