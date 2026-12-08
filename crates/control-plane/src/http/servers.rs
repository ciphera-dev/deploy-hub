//! Serveurs distants : jetons de jonction (proprietaire seulement).
//!
//! - `POST /api/servers/join-tokens { name, password, code? }` : cree un
//!   jeton a usage unique valable 1 h (`agents::enroll`). Ordre : role
//!   (proprietaire), corps et nom (422), lien agent et IP publique (409
//!   `link_not_reachable`, `public_ip_unknown`, `public_ip_not_ipv4`,
//!   `link_family_mismatch`),
//!   epingle du panneau, controles en base sans verrou (409 `name_taken`,
//!   `too_many_pending`), puis step-up (mot de passe, plus le code du second
//!   facteur si le compte en a un ; echec audite
//!   `server.join_token.create.failure`), puis dans une transaction : verrou
//!   des jetons, purge des jetons expires, memes controles, insertion du
//!   hache, consommation du code, audit `server.join_token.create`
//!   (acteur, nom, identifiant, echeance ; jamais le jeton). Le jeton n'est
//!   renvoye qu'ici, dans `join` et `command` (`Cache-Control: no-store`).
//! - `GET /api/servers/join-tokens/{id}` : etat `pending`, `connecting`,
//!   `ready` (avec `server_id`) ou `expired` ; jamais le jeton ni son hache.

use api_types::servers::{CreatedJoinToken, JoinTokenState, JoinTokenStatus, NewJoinToken};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use shared::error::ApiError;
use sqlx::PgConnection;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::client_ip::ClientIp;
use super::settings::{Admin, owner_only};
use crate::agents::enroll::{self, LinkRefusal, NameError};
use crate::auth::internal;
use crate::auth::step_up::{self, StepUp};
use crate::state::AppState;

const MAX_BODY: usize = 4 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/servers/join-tokens", post(create))
        .route("/api/servers/join-tokens/{id}", get(status))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

fn token_not_found() -> ApiError {
    ApiError::new(404, "not_found", "Jeton de jonction introuvable.")
}

fn link_refused(refusal: LinkRefusal) -> ApiError {
    ApiError::new(409, refusal.code(), refusal.explanation())
}

/// Controles en base : nom libre, nombre de jetons en attente
/// (`enroll::creation_refusal`, communs avec `ciphera admin`).
async fn create_checks(conn: &mut PgConnection, name: &str) -> Result<(), ApiError> {
    match enroll::creation_refusal(conn, name)
        .await
        .map_err(|e| internal("controles des jetons de jonction", e))?
    {
        Some(refusal) => Err(ApiError::new(409, refusal.code(), refusal.explanation())),
        None => Ok(()),
    }
}

/// `POST /api/servers/join-tokens` : le jeton n'est renvoye qu'ici.
async fn create(
    State(state): State<AppState>,
    auth: Admin,
    ClientIp(ip): ClientIp,
    body: Result<Json<NewJoinToken>, JsonRejection>,
) -> Result<Response, ApiError> {
    let actor = owner_only(&auth)?;
    let Json(input) = body.map_err(|_| {
        ApiError::new(
            422,
            "validation_failed",
            "Nom du serveur et mot de passe requis.",
        )
    })?;
    let name = enroll::clean_server_name(&input.name)
        .map_err(|e: NameError| ApiError::new(422, "validation_failed", e.explanation()))?;
    let public_ip = enroll::check_link(&state.cfg).map_err(link_refused)?;
    let pin = enroll::panel_pin(&state.cfg.config_dir)
        .map_err(|e| internal("certificat du panneau", e))?;
    // Controles d'abord, sur une connexion rendue avant le step-up : une
    // demande refusee ne coute aucun essai, et ni connexion ni transaction
    // ne sont tenues pendant Argon2.
    {
        let mut conn = state
            .db
            .acquire()
            .await
            .map_err(|e| internal("connexion a la base", e))?;
        create_checks(&mut conn, &name).await?;
    }
    let proof = match step_up::verify(
        &state,
        &auth.user,
        ip,
        input.password,
        input.code,
        "server.join_token.create.failure",
    )
    .await?
    {
        StepUp::Verified(proof) => proof,
        StepUp::Limited(response) => return Ok(response),
    };
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| internal("transaction des jetons de jonction", e))?;
    // Sous verrou : deux creations simultanees ne depassent ni le plafond
    // ni l'unicite du nom.
    enroll::lock(&mut tx)
        .await
        .map_err(|e| internal("verrou des jetons de jonction", e))?;
    enroll::purge(&mut tx)
        .await
        .map_err(|e| internal("purge des jetons de jonction", e))?;
    create_checks(&mut tx, &name).await?;
    let token = enroll::generate().map_err(|e| internal("generateur aleatoire", e))?;
    let created = enroll::insert(&mut tx, &name, &token, Some(actor))
        .await
        .map_err(|e| internal("creation du jeton de jonction", e))?;
    proof.commit(&mut tx).await?;
    enroll::audit_creation(
        &mut tx,
        Some(actor),
        "server.join_token.create",
        &name,
        &created,
    )
    .await
    .map_err(|e| internal("audit des jetons de jonction", e))?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction des jetons de jonction", e))?;

    // Port de l'acces direct tel que configure : le meme quand l'acces
    // direct est ferme par un domaine du panneau (la tache 7 y ouvre alors
    // une ecoute reduite a l'enrolement).
    let join = Zeroizing::new(enroll::join_string(
        &enroll::panel_url(public_ip, state.cfg.panel_port),
        &pin,
        &token,
    ));
    let command = enroll::install_command(&state.cfg.release_base_url, &join);
    // Chaine et commande restent en `Zeroizing` jusqu'a la serialisation
    // (le corps serialise, lui, n'est pas efface).
    let mut res = (
        StatusCode::CREATED,
        Json(CreatedJoinToken {
            id: created.id.to_string(),
            command,
            join,
            expires_at: created.expires_at,
        }),
    )
        .into_response();
    // Le jeton ne doit rester dans aucun cache.
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

/// `GET /api/servers/join-tokens/{id}`
async fn status(
    State(state): State<AppState>,
    auth: Admin,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    owner_only(&auth)?;
    let id = Uuid::parse_str(&id).map_err(|_| token_not_found())?;
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| internal("connexion a la base", e))?;
    let found = enroll::status(&mut conn, id)
        .await
        .map_err(|e| internal("etat du jeton de jonction", e))?
        .ok_or_else(token_not_found)?;
    let state = match found.state.as_str() {
        "pending" => JoinTokenState::Pending,
        "connecting" => JoinTokenState::Connecting,
        "ready" => JoinTokenState::Ready,
        _ => JoinTokenState::Expired,
    };
    Ok(Json(JoinTokenStatus {
        status: state,
        server_id: (state == JoinTokenState::Ready).then(|| found.server_id.to_string()),
        expires_at: found.expires_at,
    })
    .into_response())
}
