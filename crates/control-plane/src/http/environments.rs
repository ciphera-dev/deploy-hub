//! Environnements d'un projet (v0.2, tranche 2) :
//! `GET|POST /api/projects/{id}/environments`,
//! `PATCH|DELETE /api/projects/{id}/environments/{env}` (`{env}` : nom),
//! `POST|DELETE /api/projects/{id}/environments/{env}/move`,
//! `POST /api/projects/{id}/environments/{env}/move/finish`,
//! `GET /api/projects/{id}/environments/{env}/move` (etat d'un deplacement).
//!
//! - Lecture : `Projects` lecture (viewer et plus). Tous les environnements
//!   du projet sont rendus, meme sans serveur (base sans serveur local) :
//!   ils comptent dans le plafond de 10.
//! - Creation : `Projects` ecriture (developer et plus, D5). `copy_secrets`
//!   exige en plus `Variables` administration (admin, proprietaire, D3),
//!   sinon 403 `copy_secrets_forbidden` avant toute ecriture. Dans une
//!   transaction : `environments::create` (serveur ni revoque ni en
//!   drainage, branche unique, copie des reglages), plafonds des variables
//!   du projet (`variables::check_caps`, 422 en cas de depassement), domaine
//!   genere avec l'IP du serveur de l'environnement, audit
//!   `environment.create` (nombre de secrets copies, jamais de cle ni de
//!   valeur). Apres validation, la table des routes est renvoyee aux agents.
//! - Branche : `Projects` ecriture ; production suit la branche des
//!   reglages Git du projet (409 `production_branch_in_git_settings`).
//!   Audit `environment.update`.
//! - Deplacement (demarrer, terminer, annuler) et suppression : `Projects`
//!   administration (admin, proprietaire, D5) et confirmation renforcee
//!   `{ password, code? }`. Les refus (409 `deployment_in_progress`,
//!   `move_in_progress`, `move_not_ready`, `removal_pending`,
//!   `production_environment`, `same_server`, `server_offline`,
//!   `not_moving`, serveur refuse) sont controles avant la confirmation
//!   (`environments::check`, memes verrous et memes regles, transaction
//!   annulee) : une demande refusee ne coute aucun essai ; ils sont refaits
//!   par le geste. Le code du second facteur est consomme dans sa propre
//!   transaction, puis le geste a la sienne (comme la revocation d'un
//!   serveur). Echecs de confirmation audites `environment.move.failure`,
//!   `environment.move.finish.failure`, `environment.move.cancel.failure`,
//!   `environment.delete.failure` ; gestes audites `environment.move.start`,
//!   `environment.move.finish`, `environment.move.cancel`,
//!   `environment.delete`.
//!
//! Controle d'acces objet : un environnement n'est jamais cherche que dans
//! le projet du chemin (`environments::by_name`), une source de copie de
//! meme ; l'instance n'a qu'une organisation.

use api_types::deployments::DeploymentStatus;
use api_types::environments::{
    CancelMoveBody, EnvironmentCreated, EnvironmentServer, EnvironmentView, MoveDeployment,
    MoveDns, MoveDomain, MoveEnvironmentBody, MoveStatus, MoveView, NewEnvironmentBody,
    RemoveEnvironmentBody, UpdateEnvironmentBody,
};
use api_types::projects::ProjectStatus;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde_json::json;
use shared::error::ApiError;
use shared::ids::ServerId;
use sqlx::PgConnection;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::client_ip::ClientIp;
use crate::auth::internal;
use crate::auth::step_up::{self, StepUp};
use crate::authz::{Level, Require, Resource, allowed, lvl, res};
use crate::domain::deployments::LAUNCHED;
use crate::domain::domains;
use crate::domain::environments::{
    self as envs, EnvError, Environment, NewEnvironment, ServerRefusal,
};
use crate::domain::projects::store::{self, PRODUCTION};
use crate::domain::variables::{self as vars, VarError};
use crate::state::AppState;

const MAX_BODY: usize = 4 * 1024;

/// Etat d'un deplacement : domaines personnalises resolus au plus par
/// requete (les suivants sont rendus `unknown`).
pub const MOVE_DNS_LIMIT: usize = 20;

/// Etat d'un deplacement : duree maximale de l'ensemble des resolutions
/// (un nom qui n'a pas repondu a temps est rendu `unknown`).
pub const MOVE_DNS_DEADLINE: std::time::Duration = std::time::Duration::from_secs(6);

/// Etat d'un deplacement : resolutions en cours au plus, toutes requetes et
/// tous environnements confondus (au-dela, le nom est rendu `unknown` sans
/// etre resolu). Une place n'est rendue qu'au retour reel de `getaddrinfo`,
/// meme apres [`MOVE_DNS_DEADLINE`] : borne aussi les fils bloquants.
pub const MOVE_DNS_GLOBAL: usize = 64;

/// Etat d'un deplacement : duree de vie des resolutions gardees par
/// environnement (deux lectures rapprochees, ou plusieurs onglets ouverts,
/// ne relancent rien).
pub const MOVE_DNS_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// Adresses d'un nom ; `None` : non resolu (panne, delai, plafond, domaine
/// genere).
type Resolved = Option<Vec<std::net::IpAddr>>;

/// Resolutions gardees pour un environnement.
struct CachedDns {
    at: std::time::Instant,
    /// Domaines resolus (hote, genere), dans l'ordre de la reponse.
    domains: Vec<(String, bool)>,
    resolved: Vec<Resolved>,
}

/// Bornes des resolutions de l'etat d'un deplacement (revue P12, m1) : un
/// plafond global de resolutions en cours ([`MOVE_DNS_GLOBAL`]) et un cache
/// court par environnement ([`MOVE_DNS_CACHE_TTL`]), qui ne garde que des
/// resolutions completes (aucun nom prive de place ni hors delai). En
/// memoire seulement.
pub struct MoveDnsLimits {
    permits: std::sync::Arc<tokio::sync::Semaphore>,
    cache: std::sync::Mutex<std::collections::HashMap<Uuid, CachedDns>>,
}

impl Default for MoveDnsLimits {
    fn default() -> Self {
        Self::new(MOVE_DNS_GLOBAL)
    }
}

impl MoveDnsLimits {
    /// `permits` resolutions en cours au plus.
    pub fn new(permits: usize) -> Self {
        Self {
            permits: std::sync::Arc::new(tokio::sync::Semaphore::new(permits)),
            cache: std::sync::Mutex::default(),
        }
    }

    /// Places libres maintenant. Le plafond borne les resolutions en cours,
    /// pas le nombre de noms d'une lecture : une resolution qui repond vite
    /// rend sa place avant que la suivante ne la demande.
    pub fn available(&self) -> usize {
        self.permits.available_permits()
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<Uuid, CachedDns>> {
        // Un panic pendant une ecriture du cache ne laisse rien d'incoherent.
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Resolutions recentes de `environment`, si ses domaines n'ont pas
    /// change.
    fn cached(&self, environment: Uuid, domains: &[(String, bool)]) -> Option<Vec<Resolved>> {
        self.cache()
            .get(&environment)
            .filter(|c| c.at.elapsed() < MOVE_DNS_CACHE_TTL && c.domains == domains)
            .map(|c| c.resolved.clone())
    }

    /// Garde les resolutions de `environment` ; oublie celles qui ont expire.
    fn store(&self, environment: Uuid, domains: Vec<(String, bool)>, resolved: Vec<Resolved>) {
        let mut cache = self.cache();
        cache.retain(|_, c| c.at.elapsed() < MOVE_DNS_CACHE_TTL);
        cache.insert(
            environment,
            CachedDns {
                at: std::time::Instant::now(),
                domains,
                resolved,
            },
        );
    }
}

/// Format RFC 3339 des dates (`to_char`), comme les autres reponses.
const TS: &str = "'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/environments", get(list).post(create))
        .route(
            "/api/projects/{id}/environments/{env}",
            patch(update).delete(delete),
        )
        .route(
            "/api/projects/{id}/environments/{env}/move",
            get(move_status).post(start_move).delete(cancel_move),
        )
        .route(
            "/api/projects/{id}/environments/{env}/move/finish",
            post(finish_move),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

fn invalid(message: &str) -> ApiError {
    ApiError::new(422, "validation_failed", message)
}

fn project_not_found() -> ApiError {
    ApiError::new(404, "not_found", "Projet introuvable.")
}

fn environment_not_found() -> ApiError {
    ApiError::new(404, "not_found", "Environnement introuvable.")
}

fn unknown_server() -> ApiError {
    ApiError::new(422, "unknown_server", "Serveur introuvable.")
}

/// 409 `branch_in_use` (D4), aussi pour la branche de production.
pub(super) fn branch_in_use() -> ApiError {
    ApiError::new(
        409,
        "branch_in_use",
        "Cette branche est déjà suivie par un autre environnement du projet.",
    )
}

/// Serveur refuse pour un nouvel environnement (D2).
pub(super) fn server_refusal(r: ServerRefusal) -> ApiError {
    match r {
        ServerRefusal::Unknown => unknown_server(),
        ServerRefusal::Revoked => ApiError::new(
            409,
            "server_revoked",
            "Ce serveur est révoqué : choisissez-en un autre.",
        ),
        ServerRefusal::Draining => ApiError::new(
            409,
            "server_draining",
            "Ce serveur est en drainage : il ne reçoit plus de nouvel environnement.",
        ),
    }
}

/// Identifiant de serveur du corps : un identifiant illisible est un
/// serveur inconnu.
pub(super) fn parse_server(id: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(id).map_err(|_| unknown_server())
}

fn env_error(context: &str, e: EnvError) -> ApiError {
    match e {
        EnvError::NotFound => environment_not_found(),
        EnvError::InvalidName => ApiError::new(
            422,
            "invalid_name",
            "Nom invalide : lettres minuscules, chiffres et tirets (63 caractères au plus).",
        ),
        EnvError::InvalidBranch => ApiError::new(
            422,
            "invalid_branch",
            "Branche invalide (obligatoire pour un projet Git, sans objet pour une image).",
        ),
        EnvError::NameTaken => ApiError::new(
            409,
            "name_taken",
            "Ce nom d'environnement est déjà utilisé dans le projet.",
        ),
        EnvError::TooMany => ApiError::new(
            409,
            "too_many_environments",
            format!(
                "{} environnements au plus par projet, production comprise.",
                envs::MAX_PER_PROJECT
            ),
        ),
        EnvError::BranchInUse => branch_in_use(),
        EnvError::Server(r) => server_refusal(r),
        EnvError::Production => production_branch(),
        other => internal(context, other),
    }
}

fn production_branch() -> ApiError {
    ApiError::new(
        409,
        "production_branch_in_git_settings",
        "La branche de production se change dans les réglages Git du projet.",
    )
}

fn parse_project(id: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(id).map_err(|_| project_not_found())
}

/// 404 `environment_not_found` des routes qui visent un environnement par
/// son nom (`?env=`, `?environment=`).
pub(super) fn unknown_environment() -> ApiError {
    ApiError::new(404, "environment_not_found", "Environnement introuvable.")
}

/// Environnement `name` du projet (absent : production), en lecture seule
/// (aucun placement ecrit). Nom invalide ou inconnu dans ce projet (meme
/// s'il existe dans un autre) : 404 `environment_not_found` ; projet
/// inconnu : 404 `not_found`.
pub(super) async fn requested(
    conn: &mut PgConnection,
    project: Uuid,
    name: Option<&str>,
) -> Result<Uuid, ApiError> {
    let name = name.unwrap_or(PRODUCTION);
    if shared::validate::name(name).is_ok() {
        let found: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM environments WHERE project_id = $1 AND name = $2")
                .bind(project)
                .bind(name)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|e| internal("lecture de l'environnement", e))?;
        if let Some(environment) = found {
            return Ok(environment);
        }
    }
    project_exists(conn, project).await?;
    Err(unknown_environment())
}

async fn project_exists(conn: &mut PgConnection, project: Uuid) -> Result<(), ApiError> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM projects WHERE id = $1)")
        .bind(project)
        .fetch_one(conn)
        .await
        .map_err(|e| internal("lecture du projet", e))?;
    if exists {
        Ok(())
    } else {
        Err(project_not_found())
    }
}

/// Serveur tel que vu par le panneau (`None` : serveur disparu).
async fn server_view(
    state: &AppState,
    conn: &mut PgConnection,
    server: Uuid,
) -> sqlx::Result<Option<EnvironmentServer>> {
    let row: Option<(String, bool, bool)> = sqlx::query_as(
        "SELECT name, draining_at IS NOT NULL, revoked_at IS NOT NULL FROM servers WHERE id = $1",
    )
    .bind(server)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(name, draining, revoked)| EnvironmentServer {
        id: server.to_string(),
        name,
        online: state.agents.is_connected(ServerId(server)),
        draining,
        revoked,
    }))
}

/// Date du dernier deploiement lance et nombre de domaines d'un
/// environnement (son statut vient de `store::environment_status`, la seule
/// regle du statut d'un environnement).
async fn activity(
    conn: &mut PgConnection,
    environment: Uuid,
) -> sqlx::Result<(Option<String>, i64)> {
    // Requete fixe : `TS` et `LAUNCHED` sont des constantes du code.
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT (SELECT to_char(max(d.created_at) AT TIME ZONE 'UTC', {TS}) \
                 FROM deployments d WHERE d.environment_id = $1 AND {LAUNCHED}), \
                (SELECT count(*) FROM domains m WHERE m.environment_id = $1)"
    )))
    .bind(environment)
    .fetch_one(conn)
    .await
}

/// Vue d'un environnement.
async fn view(
    state: &AppState,
    conn: &mut PgConnection,
    env: Environment,
) -> sqlx::Result<EnvironmentView> {
    let server = match env.server_id {
        Some(s) => server_view(state, conn, s).await?,
        None => None,
    };
    let moving = match (env.moving_from, env.move_started_at) {
        (Some(from), Some(started)) => match server_view(state, conn, from).await? {
            Some(from) => Some(MoveView {
                from,
                // Millisecondes, comme les autres dates de l'API (`TS`).
                started_at: started.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
                ready_to_finish: envs::succeeded_on_target(conn, env.id).await?,
            }),
            None => None,
        },
        _ => None,
    };
    let (last_at, domains) = activity(conn, env.id).await?;
    let status: ProjectStatus = store::environment_status(conn, &state.agents, env.id).await?;
    let volumes_left_on: Vec<String> = sqlx::query_scalar(
        "SELECT s.name FROM environment_leftovers l JOIN servers s ON s.id = l.server_id \
         WHERE l.environment_id = $1 AND l.purged_at IS NULL ORDER BY s.name",
    )
    .bind(env.id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(EnvironmentView {
        id: env.id.to_string(),
        name: env.name,
        server,
        branch: env.branch,
        moving,
        domains: u32::try_from(domains).unwrap_or(u32::MAX),
        status,
        last_deployment_at: last_at,
        volumes_left_on,
    })
}

/// `GET /api/projects/{id}/environments`
async fn list(
    State(state): State<AppState>,
    _auth: Require<res::Projects, lvl::Read>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let project = parse_project(&id)?;
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| internal("connexion a la base", e))?;
    project_exists(&mut conn, project).await?;
    let environments = envs::list(&mut conn, project)
        .await
        .map_err(|e| internal("environnements du projet", e))?;
    let mut out = Vec::with_capacity(environments.len());
    for env in environments {
        out.push(
            view(&state, &mut conn, env)
                .await
                .map_err(|e| internal("vue d'un environnement", e))?,
        );
    }
    Ok(Json(out).into_response())
}

/// `POST /api/projects/{id}/environments`
async fn create(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    Path(id): Path<String>,
    body: Result<Json<NewEnvironmentBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let project = parse_project(&id)?;
    let Json(input) = body.map_err(|_| invalid("Requête invalide."))?;
    // D3 : copier les secrets demande l'administration des variables.
    if input.copy_secrets && !allowed(auth.role, Resource::Variables, Level::Admin) {
        return Err(ApiError::new(
            403,
            "copy_secrets_forbidden",
            "Copier les secrets demande le rôle administrateur ou propriétaire.",
        ));
    }
    let server = parse_server(&input.server_id)?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| internal("transaction des environnements", e))?;
    project_exists(&mut tx, project).await?;
    // Source de la copie : un environnement de ce projet seulement.
    let copy_from = match input.copy_from.as_deref() {
        None => None,
        Some(name) => {
            let found: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM environments WHERE project_id = $1 AND name = $2",
            )
            .bind(project)
            .bind(name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| internal("source de la copie", e))?;
            Some(found.ok_or_else(|| {
                ApiError::new(
                    422,
                    "unknown_copy_source",
                    "Environnement à copier introuvable dans ce projet.",
                )
            })?)
        }
    };
    let created = envs::create(
        &mut tx,
        &state.secrets,
        project,
        NewEnvironment {
            name: &input.name,
            server,
            branch: input.branch.as_deref(),
            copy_from,
            copy_secrets: input.copy_secrets,
            actor: auth.user.id,
        },
    )
    .await
    .map_err(|e| match e {
        // Projet verifie plus haut : seule la source par defaut
        // (production) peut manquer.
        EnvError::NotFound => ApiError::new(
            422,
            "unknown_copy_source",
            "Environnement à copier introuvable dans ce projet.",
        ),
        e => env_error("creation d'un environnement", e),
    })?;
    // Plafonds des variables (copie des secrets comprise), dans la meme
    // transaction : sinon toute ecriture de variable du projet serait
    // ensuite refusee.
    vars::check_caps(
        &mut tx,
        &state.secrets,
        project,
        &[(created.id, input.name.clone())],
    )
    .await
    .map_err(|e| match e {
        VarError::Invalid(m) => invalid(&m),
        other => internal("plafonds des variables", other),
    })?;
    // Domaine genere `<env>.<projet>.<ip>.sslip.io`, IP du serveur choisi.
    domains::ensure_generated(&mut tx, &state.cfg, created.id, true)
        .await
        .map_err(|e| internal("domaine genere", e))?;
    let copied_secrets: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM project_variables WHERE environment_id = $1 AND secret",
    )
    .bind(created.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| internal("secrets copies", e))?;
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, 'environment.create', 'environment', $3)",
    )
    .bind(Uuid::new_v4())
    .bind(auth.user.id)
    .bind(json!({
        "project_id": project,
        "environment_id": created.id,
        "environment": input.name,
        "server_id": server,
        "branch": input.branch,
        "copied_variables": created.copied_variables,
        // Nombre seulement : ni cle ni valeur.
        "copied_secrets": copied_secrets,
    }))
    .execute(&mut *tx)
    .await
    .map_err(|e| internal("audit des environnements", e))?;
    let env = envs::by_name(&mut tx, project, &input.name)
        .await
        .map_err(|e| internal("lecture de l'environnement", e))?
        .ok_or_else(environment_not_found)?;
    let environment = view(&state, &mut tx, env)
        .await
        .map_err(|e| internal("vue d'un environnement", e))?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction des environnements", e))?;
    if created.copied_variables > 0 {
        state.logs.invalidate(project);
    }
    domains::push_routes(&state).await;
    Ok((
        StatusCode::CREATED,
        Json(EnvironmentCreated {
            environment,
            secrets_to_provide: created.secrets_to_provide,
            not_copied_managed: created.not_copied_managed,
        }),
    )
        .into_response())
}

/// `PATCH /api/projects/{id}/environments/{env}`
async fn update(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    Path((id, name)): Path<(String, String)>,
    body: Result<Json<UpdateEnvironmentBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let project = parse_project(&id)?;
    let Json(input) = body.map_err(|_| invalid("Requête invalide."))?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| internal("transaction des environnements", e))?;
    // Verrou du projet (celui que prend `set_branch`) avant de lire
    // l'environnement : la branche d'avant, auditee, est celle vue sous ce
    // verrou, pas celle d'avant un changement concurrent.
    let locked: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM projects WHERE id = $1 FOR NO KEY UPDATE")
            .bind(project)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| internal("verrou du projet", e))?;
    locked.ok_or_else(project_not_found)?;
    // Cherche dans ce projet seulement.
    let env = envs::by_name(&mut tx, project, &name)
        .await
        .map_err(|e| internal("lecture de l'environnement", e))?
        .ok_or_else(environment_not_found)?;
    if env.name == PRODUCTION {
        return Err(production_branch());
    }
    envs::set_branch(&mut tx, env.id, &input.branch)
        .await
        .map_err(|e| env_error("branche d'un environnement", e))?;
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, 'environment.update', 'environment', $3)",
    )
    .bind(Uuid::new_v4())
    .bind(auth.user.id)
    .bind(json!({
        "project_id": project,
        "environment_id": env.id,
        "environment": env.name,
        "previous_branch": env.branch,
        "branch": input.branch,
    }))
    .execute(&mut *tx)
    .await
    .map_err(|e| internal("audit des environnements", e))?;
    let updated = envs::by_name(&mut tx, project, &name)
        .await
        .map_err(|e| internal("lecture de l'environnement", e))?
        .ok_or_else(environment_not_found)?;
    let view = view(&state, &mut tx, updated)
        .await
        .map_err(|e| internal("vue d'un environnement", e))?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction des environnements", e))?;
    Ok(Json(view).into_response())
}

// --- Deplacement et suppression (tache 8) ---------------------------------

/// Environnement `name` du projet du chemin (controle d'acces objet : jamais
/// cherche ailleurs), sans rien ecrire. 404 `not_found` sinon.
async fn target(state: &AppState, project: Uuid, name: &str) -> Result<Uuid, ApiError> {
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| internal("connexion a la base", e))?;
    let found: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM environments WHERE project_id = $1 AND name = $2")
            .bind(project)
            .bind(name)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| internal("lecture de l'environnement", e))?;
    match found {
        Some(id) => Ok(id),
        None => {
            project_exists(&mut conn, project).await?;
            Err(environment_not_found())
        }
    }
}

/// Erreurs des gestes de deplacement et de suppression.
fn gesture_error(context: &str, e: EnvError) -> ApiError {
    let conflict = |code: &'static str, message: &str| ApiError::new(409, code, message);
    match e {
        EnvError::Production => conflict(
            "production_environment",
            "L'environnement de production ne se supprime pas (supprimez le projet).",
        ),
        EnvError::Busy => conflict(
            "deployment_in_progress",
            "Un déploiement de cet environnement est en file ou en cours : attendez sa fin.",
        ),
        EnvError::MoveInProgress => conflict(
            "move_in_progress",
            "Un déplacement de cet environnement est déjà en cours : terminez-le ou annulez-le.",
        ),
        EnvError::MoveNotReady => conflict(
            "move_not_ready",
            "Aucun déploiement n'a encore réussi sur le nouveau serveur depuis le début du \
             déplacement.",
        ),
        EnvError::RemovalPending => conflict(
            "removal_pending",
            "Ce serveur n'a pas encore confirmé le retrait précédent de cet environnement : \
             réessayez quand il sera en ligne.",
        ),
        EnvError::SameServer => conflict("same_server", "L'environnement est déjà sur ce serveur."),
        EnvError::ServerOffline => conflict(
            "server_offline",
            "L'agent de ce serveur n'est pas connecté : impossible d'y déployer maintenant.",
        ),
        EnvError::NotMoving => conflict(
            "not_moving",
            "Aucun déplacement de cet environnement n'est en cours.",
        ),
        EnvError::EnvironmentHasDatabase => conflict(
            "environment_has_database",
            "Cet environnement est relié à une base de données, qui reste sur son serveur : \
             déliez-la avant de déplacer l'environnement.",
        ),
        EnvError::OpPending => conflict(
            "op_pending",
            "Une opération est en cours sur une base reliée à cet environnement : attendez sa fin.",
        ),
        other => env_error(context, other),
    }
}

/// Precontrole puis confirmation renforcee, communs aux quatre gestes :
/// une demande refusee ne coute aucun essai ; le code du second facteur
/// est consomme dans sa propre transaction (comme la revocation d'un
/// serveur) avant le geste, qui a la sienne. `Err(Ok(response))` : limite
/// de tentatives atteinte, reponse prete.
async fn confirm(
    state: &AppState,
    auth: &Require<res::Projects, lvl::Admin>,
    ip: std::net::IpAddr,
    environment: Uuid,
    op: envs::Op,
    (password, code): (Zeroizing<String>, Option<Zeroizing<String>>),
    failure_action: &str,
) -> Result<Option<Response>, ApiError> {
    envs::check(state, environment, op)
        .await
        .map_err(|e| gesture_error("precontrole d'un environnement", e))?;
    let proof = match step_up::verify(state, &auth.user, ip, password, code, failure_action).await?
    {
        StepUp::Verified(proof) => proof,
        StepUp::Limited(response) => return Ok(Some(response)),
    };
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| internal("transaction de confirmation", e))?;
    proof.commit(&mut tx).await?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction de confirmation", e))?;
    Ok(None)
}

fn password_required() -> ApiError {
    invalid("Mot de passe requis pour confirmer.")
}

/// `POST /api/projects/{id}/environments/{env}/move`
async fn start_move(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Admin>,
    ClientIp(ip): ClientIp,
    Path((id, name)): Path<(String, String)>,
    body: Result<Json<MoveEnvironmentBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let project = parse_project(&id)?;
    let Json(input) = body.map_err(|_| password_required())?;
    let environment = target(&state, project, &name).await?;
    let to = parse_server(&input.server_id)?;
    if let Some(limited) = confirm(
        &state,
        &auth,
        ip,
        environment,
        envs::Op::Move { to },
        (input.password, input.code),
        "environment.move.failure",
    )
    .await?
    {
        return Ok(limited);
    }
    envs::start_move(&state, environment, to, auth.user.id)
        .await
        .map_err(|e| gesture_error("deplacement d'un environnement", e))?;
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| internal("connexion a la base", e))?;
    let env = envs::list(&mut conn, project)
        .await
        .map_err(|e| internal("environnements du projet", e))?
        .into_iter()
        .find(|e| e.id == environment)
        .ok_or_else(environment_not_found)?;
    let view = view(&state, &mut conn, env)
        .await
        .map_err(|e| internal("vue d'un environnement", e))?;
    Ok((StatusCode::ACCEPTED, Json(view)).into_response())
}

/// `POST /api/projects/{id}/environments/{env}/move/finish`
async fn finish_move(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Admin>,
    ClientIp(ip): ClientIp,
    Path((id, name)): Path<(String, String)>,
    body: Result<Json<RemoveEnvironmentBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let project = parse_project(&id)?;
    let Json(input) = body.map_err(|_| password_required())?;
    let environment = target(&state, project, &name).await?;
    if let Some(limited) = confirm(
        &state,
        &auth,
        ip,
        environment,
        envs::Op::Finish,
        (input.password, input.code),
        "environment.move.finish.failure",
    )
    .await?
    {
        return Ok(limited);
    }
    envs::finish_move(&state, environment, input.purge_volumes, auth.user.id)
        .await
        .map_err(|e| gesture_error("fin d'un deplacement", e))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `DELETE /api/projects/{id}/environments/{env}/move`
async fn cancel_move(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Admin>,
    ClientIp(ip): ClientIp,
    Path((id, name)): Path<(String, String)>,
    body: Result<Json<CancelMoveBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let project = parse_project(&id)?;
    let Json(input) = body.map_err(|_| password_required())?;
    let environment = target(&state, project, &name).await?;
    if let Some(limited) = confirm(
        &state,
        &auth,
        ip,
        environment,
        envs::Op::Cancel,
        (input.password, input.code),
        "environment.move.cancel.failure",
    )
    .await?
    {
        return Ok(limited);
    }
    envs::cancel_move(&state, environment, auth.user.id)
        .await
        .map_err(|e| gesture_error("annulation d'un deplacement", e))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `DELETE /api/projects/{id}/environments/{env}`
async fn delete(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Admin>,
    ClientIp(ip): ClientIp,
    Path((id, name)): Path<(String, String)>,
    body: Result<Json<RemoveEnvironmentBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let project = parse_project(&id)?;
    let Json(input) = body.map_err(|_| password_required())?;
    let environment = target(&state, project, &name).await?;
    if let Some(limited) = confirm(
        &state,
        &auth,
        ip,
        environment,
        envs::Op::Delete,
        (input.password, input.code),
        "environment.delete.failure",
    )
    .await?
    {
        return Ok(limited);
    }
    envs::delete(&state, environment, input.purge_volumes, auth.user.id)
        .await
        .map_err(|e| gesture_error("suppression d'un environnement", e))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// --- Etat d'un deplacement (tache 12) ---------------------------------------

#[derive(sqlx::FromRow)]
struct MoveDeploymentRow {
    id: Uuid,
    number: i64,
    status: String,
}

/// `GET /api/projects/{id}/environments/{env}/move` : dernier deploiement
/// fait pour le nouveau serveur depuis le debut du deplacement, et cible DNS
/// de chaque domaine (resolue maintenant, hors transaction, au plus
/// [`MOVE_DNS_LIMIT`] noms en parallele et [`MOVE_DNS_DEADLINE`] en tout, ou
/// reprise du cache de [`MoveDnsLimits`]).
/// Les journaux ne nomment ni domaine ni adresse.
async fn move_status(
    State(state): State<AppState>,
    _auth: Require<res::Projects, lvl::Read>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let project = parse_project(&id)?;
    let environment = target(&state, project, &name).await?;
    let (deployment, domains, new_ips, old_ips) = {
        let mut conn = state
            .db
            .acquire()
            .await
            .map_err(|e| internal("connexion a la base", e))?;
        let moving: Option<bool> =
            sqlx::query_scalar("SELECT moving_from IS NOT NULL FROM environments WHERE id = $1")
                .bind(environment)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|e| internal("lecture de l'environnement", e))?;
        match moving {
            None => return Err(environment_not_found()),
            Some(false) => return Err(gesture_error("etat d'un deplacement", EnvError::NotMoving)),
            Some(true) => {}
        }
        // Un deploiement du deplacement n'a pas encore de serveur tant qu'il
        // est en file : seuls ceux du nouveau serveur, ou sans serveur, comptent.
        let deployment: Option<MoveDeploymentRow> = sqlx::query_as(
            "SELECT d.id, d.number, d.status FROM deployments d \
             JOIN environments e ON e.id = d.environment_id \
             WHERE e.id = $1 AND d.created_at >= e.move_started_at \
               AND (d.server_id IS NULL OR d.server_id = e.server_id) \
             ORDER BY d.created_at DESC, d.number DESC LIMIT 1",
        )
        .bind(environment)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| internal("deploiement du deplacement", e))?;
        let domains: Vec<(String, bool)> = sqlx::query_as(
            "SELECT host, generated FROM domains WHERE environment_id = $1 \
             ORDER BY generated DESC, host",
        )
        .bind(environment)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| internal("domaines du deplacement", e))?;
        let new_ips = domains::target_ips(&mut conn, &state.cfg, Some(environment))
            .await
            .map_err(|e| internal("serveur de l'environnement", e))?;
        let old_ips = domains::moving_from_ips(&mut conn, environment)
            .await
            .map_err(|e| internal("ancien serveur", e))?
            .unwrap_or((None, None));
        (deployment, domains, new_ips, old_ips)
    };

    // Resolutions hors de toute connexion a la base, en parallele, bornees,
    // et reprises du cache si l'environnement a ete lu il y a peu.
    let resolved = match state.move_dns.cached(environment, &domains) {
        Some(resolved) => resolved,
        None => {
            let (resolved, complete) = resolve_bounded(&state, &domains).await;
            // Un resultat degrade (plafond, delai) n'est pas garde : la
            // lecture suivante retente.
            if complete {
                state
                    .move_dns
                    .store(environment, domains.clone(), resolved.clone());
            }
            resolved
        }
    };
    let domains = domains
        .into_iter()
        .zip(resolved)
        .map(|((host, generated), found)| MoveDomain {
            dns: (!generated).then(|| match found {
                Some(ips) => domains::move_dns(new_ips, old_ips, &ips),
                // Panne du resolveur, delai depasse ou nom au-dela d'un plafond.
                None => MoveDns::Unknown,
            }),
            host,
            generated,
        })
        .collect();
    let deployment = deployment.map(|d| MoveDeployment {
        id: d.id.to_string(),
        number: d.number,
        status: DeploymentStatus::ALL
            .into_iter()
            .find(|s| s.as_str() == d.status)
            .unwrap_or(DeploymentStatus::Failed),
    });
    Ok(Json(MoveStatus {
        deployment,
        domains,
    })
    .into_response())
}

/// Resout les domaines personnalises (au plus [`MOVE_DNS_LIMIT`]), en
/// parallele, en [`MOVE_DNS_DEADLINE`] au total, dans la limite des places
/// globales ([`MOVE_DNS_GLOBAL`]). `None` : non resolu (genere, au-dela d'un
/// plafond, panne ou pas de reponse a temps).
///
/// Rend aussi `true` si la resolution est complete : chaque nom tente a eu
/// une place et a repondu a temps (les noms au-dela de [`MOVE_DNS_LIMIT`]
/// ne comptent pas : ils ne sont jamais resolus).
async fn resolve_bounded(state: &AppState, domains: &[(String, bool)]) -> (Vec<Resolved>, bool) {
    let mut out: Vec<Resolved> = domains.iter().map(|_| None).collect();
    let mut complete = true;
    let mut set = tokio::task::JoinSet::new();
    for (i, (host, _)) in domains
        .iter()
        .enumerate()
        .filter(|(_, (_, generated))| !generated)
        .take(MOVE_DNS_LIMIT)
    {
        // Plus de place : le nom reste `unknown`, sans attendre.
        let Ok(permit) = state.move_dns.permits.clone().try_acquire_owned() else {
            complete = false;
            break;
        };
        let dns = state.dns.clone();
        let host = host.clone();
        // `getaddrinfo` dans un fil bloquant qui porte la place : elle n'est
        // rendue qu'au retour de l'appel systeme, meme si la requete a deja
        // repondu. Des lectures repetees ne peuvent donc pas empiler les
        // resolutions, ni les fils bloquants.
        set.spawn_blocking(move || {
            let found = dns.resolve_blocking(&host);
            drop(permit);
            (i, found.ok())
        });
    }
    let finished = tokio::time::timeout(MOVE_DNS_DEADLINE, async {
        while let Some(joined) = set.join_next().await {
            if let Ok((i, found)) = joined {
                out[i] = found;
            }
        }
    })
    .await;
    complete &= finished.is_ok();
    // Noms restes sans reponse : rendus `unknown` ; leur fil continue seul
    // jusqu'au retour de getaddrinfo, en gardant sa place.
    set.detach_all();
    (out, complete)
}
