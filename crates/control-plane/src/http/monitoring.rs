//! Page Monitoring : `GET /api/metrics?server=&project=&range=` (series,
//! derniere mesure, conteneurs) et `GET /api/ws/metrics?server=` (mesures
//! en direct, WebSocket). Lecture des serveurs (viewer et plus).
//!
//! Une instance Ciphera est une seule organisation : tout serveur non
//! revoque et tout projet de l'instance lui appartiennent. Un serveur
//! inconnu ou revoque, un projet inconnu : 404 (jamais de donnees d'un
//! autre).
//!
//! Le flux suit le meme mecanisme que les logs en direct
//! ([`crate::http::ws_logs`]) : origine du panneau obligatoire, session et
//! role verifies avant la mise a niveau, droits reverifies a chaque
//! changement signale et toutes les [`REVALIDATE`] (acces retire : code
//! 1008), flux bornes par compte et par instance
//! ([`crate::domain::monitoring::live`]). Le client n'envoie rien.

use std::sync::Arc;

use api_types::metrics::{LiveMetrics, MetricsRange, MetricsServer, ServerMetrics};
use axum::extract::rejection::QueryRejection;
use axum::extract::ws::{
    Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection,
};
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use shared::error::ApiError;
use shared::ids::ServerId;
use tokio::sync::broadcast::{self, error::RecvError};
use uuid::Uuid;

use crate::auth::internal;
use crate::authz::{Require, Resource, lvl, res};
use crate::domain::metrics::FRESH;
use crate::domain::monitoring::live::{StreamRefused, StreamSlot};
use crate::domain::monitoring::{self, point};
use crate::http::client_ip::ClientIp;
use crate::http::ws_logs::{Access, REVALIDATE, SEND_TIMEOUT, SameOrigin, revoked, still_allowed};
use crate::state::AppState;

/// Periode d'envoi de l'agent (`ciphera_agent::metrics::INTERVAL`).
pub const LIVE_INTERVAL_SECS: i64 = 10;
/// Serveurs proposes au plus dans le selecteur.
pub const MAX_SERVERS: i64 = 500;
/// Taille maximale d'un message du client (il n'envoie rien d'utile).
const MAX_CLIENT_MESSAGE: usize = 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/metrics", get(metrics))
        .route("/api/ws/metrics", get(ws))
}

fn invalid(message: &str) -> ApiError {
    ApiError::new(422, "validation_failed", message)
}

fn server_not_found() -> ApiError {
    ApiError::new(404, "not_found", "Serveur introuvable.")
}

fn project_not_found() -> ApiError {
    ApiError::new(404, "not_found", "Projet introuvable.")
}

fn db(context: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| internal(context, e)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetricsQuery {
    server: Option<String>,
    project: Option<String>,
    #[serde(default)]
    range: MetricsRange,
}

/// Serveurs non revoques, le local d'abord (ordre de la vue d'ensemble).
async fn servers(state: &AppState) -> Result<Vec<MetricsServer>, ApiError> {
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, name, kind FROM servers WHERE revoked_at IS NULL \
         ORDER BY (kind = 'local') DESC, created_at, name LIMIT $1",
    )
    .bind(MAX_SERVERS)
    .fetch_all(&state.db)
    .await
    .map_err(db("liste des serveurs"))?;
    Ok(rows
        .into_iter()
        .map(|(id, name, kind)| {
            let online = state.agents.is_connected(ServerId(id));
            MetricsServer {
                id: id.to_string(),
                name,
                kind,
                online,
                link_error: state.agents.link_error(ServerId(id)).filter(|_| !online),
            }
        })
        .collect())
}

/// `GET /api/metrics`
async fn metrics(
    State(state): State<AppState>,
    _auth: Require<res::Servers, lvl::Read>,
    query: Result<Query<MetricsQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(q) = query
        .map_err(|_| invalid("Paramètres invalides (période : 15m, 1h, 6h, 24h, 7d ou 30d)."))?;
    let now = state.clock.unix_secs();
    let servers = servers(&state).await?;
    let server = match q.server.as_deref() {
        Some(id) => {
            let id = Uuid::parse_str(id).map_err(|_| server_not_found())?;
            Some(
                servers
                    .iter()
                    .find(|s| s.id == id.to_string())
                    .cloned()
                    .ok_or_else(server_not_found)?,
            )
        }
        None => servers.first().cloned(),
    };
    let project = match q.project.as_deref() {
        Some(id) => {
            let id = Uuid::parse_str(id).map_err(|_| project_not_found())?;
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM projects WHERE id = $1)")
                    .bind(id)
                    .fetch_one(&state.db)
                    .await
                    .map_err(db("lecture du projet"))?;
            if !exists {
                return Err(project_not_found());
            }
            Some(id)
        }
        None => None,
    };
    let mut body = ServerMetrics {
        servers,
        server: server.clone(),
        range: q.range,
        resolution: if q.range.hourly() {
            api_types::metrics::MetricsResolution::Hourly
        } else {
            api_types::metrics::MetricsResolution::Raw
        },
        step_secs: 0,
        last_at: None,
        fresh: false,
        stale_after_secs: FRESH.as_secs() as i64,
        live_interval_secs: LIVE_INTERVAL_SECS,
        current: None,
        points: Vec::new(),
        containers: Vec::new(),
    };
    if let Some(server) = server {
        let id = Uuid::parse_str(&server.id).map_err(|_| server_not_found())?;
        let mut conn = state
            .db
            .acquire()
            .await
            .map_err(db("connexion a la base"))?;
        let (resolution, step, points) = monitoring::series(&mut conn, id, q.range, now)
            .await
            .map_err(db("series du serveur"))?;
        body.resolution = resolution;
        body.step_secs = step;
        body.points = points;
        if let Some(last) = monitoring::latest(&mut conn, id)
            .await
            .map_err(db("derniere mesure"))?
        {
            body.containers = monitoring::containers(&mut conn, id, last.t, project)
                .await
                .map_err(db("conteneurs mesures"))?;
            body.last_at = Some((last.t * 1000.0).round() as i64);
            body.fresh = last.t > now - FRESH.as_secs_f64();
            body.current = Some(point(&last));
        }
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WsQuery {
    server: String,
}

fn refused(why: StreamRefused) -> ApiError {
    match why {
        StreamRefused::Instance => ApiError::new(
            503,
            "too_many_streams",
            "Trop de flux de mesures ouverts. Réessayez plus tard.",
        ),
        StreamRefused::User => ApiError::new(
            429,
            "too_many_streams",
            "Trop de flux de mesures ouverts pour ce compte (8 au plus). Fermez une page Monitoring et réessayez.",
        ),
    }
}

/// `GET /api/ws/metrics`
async fn ws(
    State(state): State<AppState>,
    _origin: SameOrigin,
    ClientIp(ip): ClientIp,
    auth: Require<res::Servers, lvl::Read>,
    query: Result<Query<WsQuery>, QueryRejection>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let Query(q) = query.map_err(|_| invalid("Indiquez un serveur."))?;
    let upgrade = upgrade
        .map_err(|_| ApiError::new(400, "websocket_required", "Connexion WebSocket attendue."))?;
    let server = Uuid::parse_str(&q.server).map_err(|_| server_not_found())?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM servers WHERE id = $1 AND revoked_at IS NULL)",
    )
    .bind(server)
    .fetch_one(&state.db)
    .await
    .map_err(db("lecture du serveur"))?;
    if !exists {
        return Err(server_not_found());
    }
    let slot = state.metrics.reserve(auth.user.id).map_err(refused)?;
    // Inscrit des maintenant : aucune mesure manquee entre la reponse et
    // le debut du flux.
    let live = state.metrics.subscribe();
    Ok(upgrade
        .max_message_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| {
            let access = Access {
                session: auth.user.session.id,
                ip,
            };
            stream(socket, state, server, access, (slot, live))
        })
        .into_response())
}

/// Serveur toujours present et non revoque (erreur de lecture : non).
async fn server_active(state: &AppState, server: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM servers WHERE id = $1 AND revoked_at IS NULL)")
        .bind(server)
        .fetch_one(&state.db)
        .await
        .unwrap_or(false)
}

/// Le flux peut continuer : droits du compte inchanges et serveur non
/// revoque entre-temps (sinon fermeture 1008, sans reconnexion).
async fn allowed(state: &AppState, access: &Access, server: Uuid) -> bool {
    still_allowed(state, access, Resource::Servers).await && server_active(state, server).await
}

async fn send(socket: &mut WebSocket, message: &LiveMetrics) -> bool {
    let Ok(json) = serde_json::to_string(message) else {
        return false;
    };
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::Text(json.into()))).await,
        Ok(Ok(()))
    )
}

async fn stream(
    mut socket: WebSocket,
    state: AppState,
    server: Uuid,
    access: Access,
    (_slot, mut live): (StreamSlot, broadcast::Receiver<Arc<LiveMetrics>>),
) {
    let mut changes = state.access.subscribe();
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + REVALIDATE, REVALIDATE);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let id = server.to_string();
    let mut sent: Option<Arc<LiveMetrics>> = None;
    if let Some(latest) = state.metrics.latest(server) {
        if !send(&mut socket, &latest).await {
            return;
        }
        sent = Some(latest);
    }
    loop {
        tokio::select! {
            message = live.recv() => match message {
                Ok(message) => {
                    if message.server_id != id
                        || sent.as_ref().is_some_and(|s| Arc::ptr_eq(s, &message))
                    {
                        continue;
                    }
                    if !send(&mut socket, &message).await {
                        break;
                    }
                    sent = Some(message);
                }
                // En retard : les mesures perdues sont remplacees par la
                // suivante.
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            changed = changes.changed() => {
                if changed.is_err() || !allowed(&state, &access, server).await {
                    revoked(&mut socket).await;
                    break;
                }
            }
            _ = tick.tick() => {
                if !allowed(&state, &access, server).await {
                    revoked(&mut socket).await;
                    break;
                }
            }
        }
    }
}
