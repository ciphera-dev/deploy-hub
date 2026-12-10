//! Apercu et services d'un projet : `GET /api/projects/{id}/overview`,
//! `GET /api/projects/{id}/services` et
//! `POST /api/projects/{id}/services/{sid}/{restart,stop}`.
//!
//! Lecture : viewer et plus (`Projects`). Redemarrage et arret : developer
//! et plus (`Deployments` en ecriture, comme le redemarrage du projet),
//! sous CSRF et audites. La disponibilite vient de l'etat du conteneur servi
//! remonte par l'agent ; requetes, latence et erreurs restent vides (aucune
//! source en v0.1) ; le domaine, tant qu'aucun n'est configure.

use api_types::project_overview::{
    OverviewMetrics, ProjectOverview, ServiceActionAccepted, Sparkline, UpdateService,
};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use shared::error::ApiError;
use uuid::Uuid;

use crate::auth::internal;
use crate::authz::{Reads, Require, lvl, res};
use crate::domain::deployments::{self, Filter};
use crate::domain::metrics;
use crate::domain::projects::services::{self, Action, ActionError, Target};
use crate::domain::projects::store;
use crate::state::AppState;

/// Deploiements de l'activite recente.
const ACTIVITY: i64 = 4;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects/{id}/overview", get(overview))
        .route("/api/projects/{id}/services", get(list))
        .route("/api/projects/{id}/services/{sid}", patch(update))
        .route("/api/projects/{id}/services/{sid}/restart", post(restart))
        .route("/api/projects/{id}/services/{sid}/stop", post(stop))
        .layer(DefaultBodyLimit::max(4 * 1024))
}

fn not_found() -> ApiError {
    ApiError::new(404, "not_found", "Projet introuvable.")
}

fn parse_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(id).map_err(|_| not_found())
}

/// `?env=` des routes d'un projet qui visent un environnement (absent :
/// production, comme en v0.1).
#[derive(Deserialize, Default)]
pub(super) struct EnvQuery {
    env: Option<String>,
}

impl EnvQuery {
    /// Nom demande ; requete illisible : 422.
    pub(super) fn name(
        query: Result<Query<EnvQuery>, QueryRejection>,
    ) -> Result<Option<String>, ApiError> {
        let Query(q) =
            query.map_err(|_| ApiError::new(422, "validation_failed", "Paramètres invalides."))?;
        Ok(q.env)
    }
}

/// Erreurs d'un ordre envoye a l'agent (redemarrage, arret), communes au
/// projet et a ses services.
pub(super) fn action_error(
    context: &str,
    e: ActionError,
    missing: &'static str,
    nothing: &'static str,
) -> ApiError {
    match e {
        ActionError::NotFound => ApiError::new(404, "not_found", missing),
        ActionError::NothingServing => ApiError::new(409, "nothing_serving", nothing),
        ActionError::AgentUnavailable => ApiError::new(
            503,
            "agent_unavailable",
            "Le serveur du projet est injoignable. Réessayez plus tard.",
        ),
        ActionError::Db(e) => internal(context, e),
    }
}

/// Services de l'environnement `environment` du projet ; `None` : projet
/// introuvable.
async fn environment_services(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    project: Uuid,
    environment: Uuid,
) -> Result<Vec<api_types::project_overview::ProjectService>, ApiError> {
    let name: String = sqlx::query_scalar("SELECT name FROM environments WHERE id = $1")
        .bind(environment)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| internal("lecture de l'environnement", e))?;
    let all = services::list(state, conn, project)
        .await
        .map_err(|e| internal("lecture des services", e))?
        .ok_or_else(not_found)?;
    Ok(all.into_iter().filter(|s| s.environment == name).collect())
}

/// `GET /api/projects/{id}/overview[?env=]` : apercu d'un environnement
/// (production par defaut).
async fn overview(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Read>,
    Path(id): Path<String>,
    query: Result<Query<EnvQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let env = EnvQuery::name(query)?;
    // Deploiements et services : seulement aux roles qui les lisent.
    let reads = Reads::of(auth.role);
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| internal("connexion a la base", e))?;
    let environment = super::environments::requested(&mut conn, id, env.as_deref()).await?;
    let status = store::environment_status(&mut conn, &state.agents, environment)
        .await
        .map_err(|e| internal("etat de l'environnement", e))?;
    let services = environment_services(&state, &mut conn, id, environment).await?;
    let served = services::serving(&mut conn, environment)
        .await
        .map_err(|e| internal("lecture du deploiement servi", e))?;
    let production = match served.filter(|_| reads.deployments) {
        Some((deployment, _)) => deployments::get(&mut conn, deployment)
            .await
            .map_err(|e| internal("lecture du deploiement servi", e))?,
        None => None,
    };
    let activity = deployments::list(
        &state.db,
        &Filter {
            project: Some(id),
            environment: Some(environment),
            status: None,
            limit: ACTIVITY,
        },
    )
    .await
    .map_err(|e| internal("activite du projet", e))?;
    let domain = crate::domain::domains::primary_host(&mut conn, environment)
        .await
        .map_err(|e| internal("domaine du projet", e))?;
    let service_ids: Vec<Uuid> = services
        .iter()
        .filter_map(|s| Uuid::parse_str(&s.id).ok())
        .collect();
    let (uptime, uptime_series) = metrics::uptime(&mut conn, &service_ids, state.clock.unix_secs())
        .await
        .map_err(|e| internal("disponibilite du projet", e))?;
    Ok(Json(ProjectOverview {
        status,
        production,
        domain,
        metrics: OverviewMetrics {
            uptime: Sparkline {
                value: uptime,
                series: uptime_series,
            },
            ..OverviewMetrics::default()
        },
        services: reads.servers.then_some(services),
        activity: reads.deployments.then_some(activity),
    })
    .into_response())
}

/// `GET /api/projects/{id}/services[?env=]` : services d'un environnement
/// (production par defaut).
async fn list(
    State(state): State<AppState>,
    _auth: Require<res::Projects, lvl::Read>,
    Path(id): Path<String>,
    query: Result<Query<EnvQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let env = EnvQuery::name(query)?;
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| internal("connexion a la base", e))?;
    let environment = super::environments::requested(&mut conn, id, env.as_deref()).await?;
    let services = environment_services(&state, &mut conn, id, environment).await?;
    Ok(Json(services).into_response())
}

async fn service_action(
    state: &AppState,
    actor: Uuid,
    project: &str,
    service: &str,
    action: Action,
) -> Result<Response, ApiError> {
    let missing = "Service introuvable.";
    let not_found = || ApiError::new(404, "not_found", missing);
    let project = Uuid::parse_str(project).map_err(|_| not_found())?;
    let service = Uuid::parse_str(service).map_err(|_| not_found())?;
    let deployment = services::act(state, actor, project, Target::Service(service), action)
        .await
        .map_err(|e| {
            action_error(
                "ordre au service",
                e,
                missing,
                "Aucun déploiement en ligne pour ce service.",
            )
        })?;
    Ok((
        StatusCode::ACCEPTED,
        Json(ServiceActionAccepted {
            deployment_id: deployment.to_string(),
        }),
    )
        .into_response())
}

/// `PATCH /api/projects/{id}/services/{sid}` : reglages de securite.
async fn update(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    Path((id, sid)): Path<(String, String)>,
    body: Result<Json<UpdateService>, JsonRejection>,
) -> Result<Response, ApiError> {
    let missing = || ApiError::new(404, "not_found", "Service introuvable.");
    let project = Uuid::parse_str(&id).map_err(|_| missing())?;
    let service = Uuid::parse_str(&sid).map_err(|_| missing())?;
    let Json(body) =
        body.map_err(|_| ApiError::new(422, "validation_failed", "Corps de requête invalide."))?;
    let run_as = body.run_as.as_deref().filter(|u| !u.is_empty());
    if let Some(u) = run_as
        && !proto::valid_run_as(u)
    {
        return Err(ApiError::new(
            422,
            "validation_failed",
            "Utilisateur invalide : un uid numérique, ou uid:gid (par exemple 1000:1000).",
        ));
    }
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| internal("connexion a la base", e))?;
    let found = services::update_security(
        &mut conn,
        auth.user.id,
        project,
        service,
        run_as,
        body.read_only_rootfs,
    )
    .await
    .map_err(|e| internal("reglages du service", e))?;
    if !found {
        return Err(missing());
    }
    let services = services::list(&state, &mut conn, project)
        .await
        .map_err(|e| internal("lecture des services", e))?
        .ok_or_else(missing)?;
    let service = services
        .into_iter()
        .find(|s| Uuid::parse_str(&s.id).ok() == Some(service))
        .ok_or_else(missing)?;
    Ok(Json(service).into_response())
}

/// `POST /api/projects/{id}/services/{sid}/restart`
async fn restart(
    State(state): State<AppState>,
    auth: Require<res::Deployments, lvl::Write>,
    Path((id, sid)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    service_action(&state, auth.user.id, &id, &sid, Action::Restart).await
}

/// `POST /api/projects/{id}/services/{sid}/stop`
async fn stop(
    State(state): State<AppState>,
    auth: Require<res::Deployments, lvl::Write>,
    Path((id, sid)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    service_action(&state, auth.user.id, &id, &sid, Action::Stop).await
}
