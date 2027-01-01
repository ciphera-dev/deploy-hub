//! Serveurs : liste, detail, renommage, drainage, revocation, et jetons de
//! jonction des serveurs distants (proprietaire seulement).
//!
//! - `GET /api/servers` (`Servers` lecture) : serveurs non revoques, le
//!   local d'abord ; `?revoked=true` : seulement les revoques, du plus
//!   recent au plus ancien. Au plus 500, `X-Truncated: true` au-dela. `GET
//!   /api/servers/{id}` : un serveur, revoque compris. Etat en ligne :
//!   registre des agents (`is_connected`), jamais `last_seen_at`. Les champs
//!   venus de `NodeInfo` (`hostname`, `os`, `kernel`, `arch`,
//!   `agent_version`) sont des donnees de l'agent, nettoyees a l'ecriture
//!   (`agents::servers::record_node_info`), rendues comme texte et jamais
//!   utilisees ici pour une decision ; le role vient de `servers.role`.
//!   Cles SSH (revue T14 I1, I2) : `ssh_keys_status`, etat de la derniere
//!   action `ssh_keys` (refusee, echouee ou sans reponse : le noeud peut
//!   garder des cles retirees du panneau) ; `ssh_keys_resync`, marqueur
//!   pose par la suppression d'une cle qu'il portait (`http::ssh_keys`).
//! - `PATCH /api/servers/{id} { name?, draining?, public_ipv4?, public_ipv6? }`
//!   (`Servers` admin) : `agents::servers::update` (memes regles de nom que
//!   les jetons, sous le verrou des jetons). IP : adresse d'hote unicast
//!   globale de la bonne famille (`servers::suggested_public_ip` doit la
//!   rendre telle quelle, sinon 422 `ip_not_public`), `null` l'efface ;
//!   changee, le domaine genere de ses environnements est recree, les
//!   certificats des anciens hotes retires et la table des routes renvoyee.
//!   Le serveur local ne se renomme ni ne se draine (409 `local_server`) :
//!   il porte le nom reserve `local`, et c'est lui qui sert le panneau (le
//!   drainer bloquerait ses environnements) ; ses IP viennent de sa
//!   configuration (`CIPHERA_PUBLIC_IP`, `CIPHERA_PUBLIC_IP6`).
//! - `GET /api/servers/{id}/environments` (`Servers` lecture) :
//!   environnements places sur le serveur ou qui le quittent ; `environments`
//!   du serveur en donne le nombre.
//! - `DELETE /api/servers/{id} { password, code? }` (proprietaire +
//!   step-up) : `agents::servers::revoke` (commune avec `ciphera admin
//!   revoke-agent`), connexion fermee tout de suite. Controles (404, 409
//!   `local_server`, 409 `server_revoked`, 409 `server_has_environments`
//!   tant qu'un environnement y est place ou le quitte) avant le step-up :
//!   une demande refusee ne coute aucun essai. Echec du step-up audite
//!   `server.revoke.failure`.
//!
//! - `POST /api/servers/join-tokens { name, password, code? }` : cree un
//!   jeton a usage unique valable 1 h (`agents::enroll`). Ordre : role
//!   (proprietaire), corps et nom (422), lien agent et IP publique (409
//!   `link_not_reachable`, `public_ip_unknown`, `public_ip_not_ipv4`,
//!   `link_family_mismatch`), cle des ordres (409 `ops_signer_unavailable`),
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
//!
//! - `POST /api/servers/{id}/ops { kind, version?, password, code? }` :
//!   action serveur (`agents::ops`). `reboot`, `system_update`,
//!   `agent_update` (version `vX.Y.Z`) et `renew_cert` : `Servers` admin ;
//!   `reset_root_password` : proprietaire ; `ssh_keys` : refuse ici (route
//!   des cles SSH, `http::ssh_keys`). Controles (404, 409 `server_revoked`, `local_server`,
//!   `agent_offline`, `agent_outdated`, `ops_signer_unavailable`,
//!   `op_in_progress`, `already_on_version`…) avant le step-up (echec
//!   audite `server.op.failure` ; non-proprietaire sur
//!   `reset_root_password` : 403 audite `server.op.forbidden`) ; puis
//!   ligne `sent`, audit `server.op.<kind>`, ordre signe et envoye. `202 { op_id }`.
//! - `GET /api/servers/{id}/ops` (`Servers` lecture) : 50 dernieres
//!   actions ; `GET /api/servers/{id}/ops/{opId}` : une action
//!   (`Cache-Control: no-store`), avec le mot de passe root une seule fois
//!   pour le compte qui l'a demande, s'il est encore proprietaire (lecture auditee
//!   `server.op.root_password.read`, sans le secret). Issues marquees
//!   `reported_by_server` : rapportees par l'agent, non authentifiees.

use std::net::IpAddr;

use api_types::servers::{
    CreatedJoinToken, CreatedServerOp, JoinTokenState, JoinTokenStatus, NewJoinToken, NewServerOp,
    RevokeServer, Server, ServerEnvironment, ServerKind, ServerOpKind, ServerOpStatus,
    ServerOperation, ServerRole, ServerStatus, UpdateServer,
};
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use shared::error::ApiError;
use shared::ids::ServerId;
use sqlx::PgConnection;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::client_ip::ClientIp;
use super::settings::{Admin, owner_only};
use crate::agents::enroll::{self, LinkRefusal, NameError};
use crate::agents::ops::{self, OpError, OpKind};
use crate::agents::servers::{self, Changes, ManageError, Revocation};
use crate::auth::internal;
use crate::auth::step_up::{self, StepUp};
use crate::authz::{Require, Role, forbidden, lvl, res};
use crate::domain::domains;
use crate::domain::environments::{self as envs, SERVER_OR_LOCAL};
use crate::state::AppState;

const MAX_BODY: usize = 4 * 1024;
/// Serveurs rendus au plus par la liste ; au-dela, la reponse porte
/// [`TRUNCATED_HEADER`].
pub const MAX_SERVERS: i64 = 500;
/// En-tete `X-Truncated: true` : la liste a ete coupee a [`MAX_SERVERS`].
pub const TRUNCATED_HEADER: &str = "x-truncated";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/servers", get(list))
        .route(
            "/api/servers/{id}",
            get(detail).patch(update).delete(revoke),
        )
        .route("/api/servers/{id}/environments", get(environments))
        .route("/api/servers/{id}/ops", get(list_ops).post(start_op))
        .route("/api/servers/{id}/ops/{op_id}", get(get_op))
        .route("/api/servers/join-tokens", post(create))
        .route("/api/servers/join-tokens/{id}", get(status))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

// --- Serveurs -------------------------------------------------------------

pub(super) fn server_not_found() -> ApiError {
    ApiError::new(404, "not_found", "Serveur introuvable.")
}

fn manage_error(e: ManageError) -> ApiError {
    match e {
        ManageError::NotFound => server_not_found(),
        ManageError::LocalServer => ApiError::new(
            409,
            "local_server",
            "Le serveur local fait tourner le panneau : il ne se révoque, ne se renomme ni ne se \
             met en drainage.",
        ),
        ManageError::Revoked => ApiError::new(
            409,
            "server_revoked",
            "Ce serveur est révoqué : il ne peut plus être modifié.",
        ),
        ManageError::NameTaken => ApiError::new(
            409,
            enroll::CreateRefusal::NameTaken.code(),
            enroll::CreateRefusal::NameTaken.explanation(),
        ),
        ManageError::HasEnvironments(names) => has_environments(&names),
        ManageError::HasDatabases(names) => has_databases(&names),
        ManageError::Db(e) => internal("serveurs", e),
    }
}

/// Date en RFC 3339 (UTC, millisecondes).
const TS: &str = "'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'";

/// Ligne `servers` rendue par l'API.
#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    name: String,
    kind: String,
    role: String,
    address: Option<String>,
    hostname: Option<String>,
    os: Option<String>,
    kernel: Option<String>,
    arch: Option<String>,
    agent_version: Option<String>,
    proto_version: Option<i32>,
    last_seen_at: Option<String>,
    created_at: String,
    draining: bool,
    revoked_at: Option<String>,
    ssh_keys_status: Option<String>,
    ssh_keys_resync: bool,
    public_ipv4: Option<String>,
    public_ipv6: Option<String>,
    environments: i64,
    databases: i64,
}

/// Selection des serveurs.
enum Which {
    Active,
    Revoked,
    One(Uuid),
}

/// Lignes choisies, au plus [`MAX_SERVERS`] ; vrai en second si la liste a
/// ete coupee. Les revoques, du plus recent au plus ancien (les plus
/// recents ne sont jamais coupes) ; les autres, le local d'abord, puis par
/// date d'ajout.
async fn rows(state: &AppState, which: Which) -> Result<(Vec<Row>, bool), ApiError> {
    let (filter, order) = match which {
        Which::Active => (
            "revoked_at IS NULL",
            "(kind = 'local') DESC, created_at, name, id",
        ),
        Which::Revoked => ("revoked_at IS NOT NULL", "revoked_at DESC, id"),
        Which::One(_) => ("id = $2", "id"),
    };
    let sql = format!(
        "SELECT id, name, kind, role, address, hostname, os, kernel, arch, agent_version, \
                proto_version, \
                to_char(last_seen_at AT TIME ZONE 'UTC', {TS}) AS last_seen_at, \
                to_char(created_at AT TIME ZONE 'UTC', {TS}) AS created_at, \
                draining_at IS NOT NULL AS draining, \
                to_char(revoked_at AT TIME ZONE 'UTC', {TS}) AS revoked_at, \
                (SELECT o.status FROM server_ops o \
                 WHERE o.server_id = servers.id AND o.kind = 'ssh_keys' \
                 ORDER BY o.created_at DESC, o.id DESC LIMIT 1) AS ssh_keys_status, \
                ssh_keys_resync_at IS NOT NULL AS ssh_keys_resync, \
                host(public_ipv4) AS public_ipv4, host(public_ipv6) AS public_ipv6, \
                (SELECT count(*) FROM environments e \
                 WHERE {SERVER_OR_LOCAL} = servers.id OR e.moving_from = servers.id) \
                    AS environments, \
                (SELECT count(*) FROM databases d WHERE d.server_id = servers.id) AS databases \
         FROM servers WHERE {filter} \
         ORDER BY {order} LIMIT $1"
    );
    // Une ligne de plus que le plafond : savoir si la liste est coupee.
    let mut query = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(sql)).bind(MAX_SERVERS + 1);
    if let Which::One(id) = which {
        query = query.bind(id);
    }
    let mut found = query
        .fetch_all(&state.db)
        .await
        .map_err(|e| internal("liste des serveurs", e))?;
    let max = MAX_SERVERS as usize;
    let truncated = found.len() > max;
    found.truncate(max);
    Ok((found, truncated))
}

/// Instant Unix en RFC 3339 (UTC, millisecondes : meme forme que [`TS`]).
fn rfc3339(unix: i64) -> Option<String> {
    jiff::Timestamp::from_second(unix)
        .ok()
        .map(|t| t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// Serveur de l'API : etat en ligne, version de l'agent et certificat
/// lus dans le registre des agents.
fn to_server(state: &AppState, r: Row) -> Server {
    let id = ServerId(r.id);
    let online = state.agents.is_connected(id);
    let revoked = r.revoked_at.is_some();
    let status = if revoked {
        ServerStatus::Revoked
    } else if r.draining {
        ServerStatus::Draining
    } else if online {
        ServerStatus::Online
    } else {
        ServerStatus::Offline
    };
    let proto_version = r.proto_version.and_then(|v| u16::try_from(v).ok());
    Server {
        id: r.id.to_string(),
        name: r.name,
        kind: if r.kind == "local" {
            ServerKind::Local
        } else {
            ServerKind::Remote
        },
        role: if r.role == "control" {
            ServerRole::Control
        } else {
            ServerRole::Node
        },
        status,
        online,
        address: r.address,
        hostname: r.hostname,
        os: r.os,
        kernel: r.kernel,
        arch: r.arch,
        agent_version: r.agent_version,
        proto_version,
        last_seen_at: r.last_seen_at,
        created_at: r.created_at,
        draining: r.draining,
        revoked_at: r.revoked_at,
        cert_expires_at: state.agents.cert_not_after(id).and_then(rfc3339),
        link_error: state.agents.link_error(id).filter(|_| !online),
        outdated_agent: proto_version.is_some_and(|v| v < proto::PROTO_VERSION),
        ssh_keys_status: r.ssh_keys_status.as_deref().map(op_status),
        ssh_keys_resync: r.ssh_keys_resync,
        public_ipv4: r.public_ipv4,
        public_ipv6: r.public_ipv6,
        environments: u32::try_from(r.environments).unwrap_or(u32::MAX),
        databases: u32::try_from(r.databases).unwrap_or(u32::MAX),
    }
}

fn parse_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| server_not_found())
}

async fn one(state: &AppState, id: Uuid) -> Result<Server, ApiError> {
    rows(state, Which::One(id))
        .await?
        .0
        .into_iter()
        .next()
        .map(|r| to_server(state, r))
        .ok_or_else(server_not_found)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    #[serde(default)]
    revoked: bool,
}

/// `GET /api/servers`
async fn list(
    State(state): State<AppState>,
    _auth: Require<res::Servers, lvl::Read>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(q) = query
        .map_err(|_| ApiError::new(422, "validation_failed", "Paramètre invalide (revoked)."))?;
    let which = if q.revoked {
        Which::Revoked
    } else {
        Which::Active
    };
    let (found, truncated) = rows(&state, which).await?;
    let list: Vec<Server> = found.into_iter().map(|r| to_server(&state, r)).collect();
    let mut res = Json(list).into_response();
    if truncated {
        res.headers_mut()
            .insert(TRUNCATED_HEADER, HeaderValue::from_static("true"));
    }
    Ok(res)
}

/// `GET /api/servers/{id}`
async fn detail(
    State(state): State<AppState>,
    _auth: Require<res::Servers, lvl::Read>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    Ok(Json(one(&state, id).await?).into_response())
}

/// `PATCH /api/servers/{id}`
async fn update(
    State(state): State<AppState>,
    auth: Require<res::Servers, lvl::Admin>,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    body: Result<Json<UpdateServer>, JsonRejection>,
) -> Result<Response, ApiError> {
    let invalid = || {
        ApiError::new(
            422,
            "validation_failed",
            "Nom, drainage ou IP publique attendus (IPv4 et IPv6 dans leur champ).",
        )
    };
    let Json(input) = body.map_err(|_| invalid())?;
    if input.name.is_none()
        && input.draining.is_none()
        && input.public_ipv4.is_none()
        && input.public_ipv6.is_none()
    {
        return Err(invalid());
    }
    // Adresse publique telle quelle : ni privee, ni partagee, ni reservee,
    // ni de transition, jamais une IPv4 ecrite en IPv6.
    let public = |ip: IpAddr| servers::suggested_public_ip(ip) == Some(ip);
    let not_public = || {
        ApiError::new(
            422,
            "ip_not_public",
            "Adresse non publique : le DNS des domaines doit viser une adresse joignable depuis \
             Internet.",
        )
    };
    if let Some(Some(v4)) = input.public_ipv4
        && !public(IpAddr::V4(v4))
    {
        return Err(not_public());
    }
    if let Some(Some(v6)) = input.public_ipv6
        && !public(IpAddr::V6(v6))
    {
        return Err(not_public());
    }
    let name = input
        .name
        .as_deref()
        .map(enroll::clean_server_name)
        .transpose()
        .map_err(|e: NameError| ApiError::new(422, "validation_failed", e.explanation()))?;
    let id = parse_id(&id)?;
    let ips_changed = input.public_ipv4.is_some() || input.public_ipv6.is_some();
    if ips_changed {
        // Changer une IP publique redirige le domaine genere des
        // environnements du serveur et la cible de leurs DNS : confirmation
        // renforcee. Controles d'abord (aucun essai consomme), refaits sous
        // verrou par `servers::update`.
        let found: Option<(bool, bool, String)> = sqlx::query_as(
            "SELECT kind = 'local', revoked_at IS NOT NULL, name FROM servers WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| internal("lecture du serveur", e))?;
        let current = match found {
            None => return Err(server_not_found()),
            Some((true, _, _)) => return Err(local_server_ips()),
            Some((_, true, _)) => return Err(manage_error(ManageError::Revoked)),
            Some((_, _, current)) => current,
        };
        // Nom deja pris (meme regle que `servers::update`, qui la refait sous
        // verrou ; l'index unique reste le garde-fou) : refuse avant le
        // mot de passe, pour ne pas consommer la preuve.
        if let Some(new_name) = name.as_deref()
            && !new_name.eq_ignore_ascii_case(&current)
        {
            let mut conn = state
                .db
                .acquire()
                .await
                .map_err(|e| internal("connexion a la base", e))?;
            if enroll::name_taken(&mut conn, new_name)
                .await
                .map_err(|e| internal("lecture des noms", e))?
            {
                return Err(manage_error(ManageError::NameTaken));
            }
        }
        let Some(password) = input.password else {
            return Err(ApiError::new(
                422,
                "password_required",
                "Mot de passe requis pour changer une IP publique.",
            ));
        };
        let proof = match step_up::verify(
            &state,
            &auth.user,
            ip,
            password,
            input.code,
            "server.public_ip.failure",
        )
        .await?
        {
            StepUp::Verified(proof) => proof,
            StepUp::Limited(response) => return Ok(response),
        };
        // Code consomme et tentatives validees dans leur transaction : un
        // code rejoue est refuse ici, sans rien changer.
        let mut tx = state
            .db
            .begin()
            .await
            .map_err(|e| internal("transaction de confirmation", e))?;
        proof.commit(&mut tx).await?;
        tx.commit()
            .await
            .map_err(|e| internal("transaction de confirmation", e))?;
    }
    let changes = Changes {
        name,
        draining: input.draining,
        public_ipv4: input.public_ipv4,
        public_ipv6: input.public_ipv6,
    };
    let removed_hosts =
        servers::update(&state.db, &state.cfg, ServerId(id), auth.user.id, &changes)
            .await
            .map_err(|e| match e {
                ManageError::LocalServer if ips_changed => local_server_ips(),
                e => manage_error(e),
            })?;
    if ips_changed {
        domains::push_routes(&state).await;
        domains::remove_certificates(&state, &removed_hosts);
    }
    Ok(Json(one(&state, id).await?).into_response())
}

fn local_server_ips() -> ApiError {
    ApiError::new(
        409,
        "local_server",
        "Les IP publiques du serveur local viennent de sa configuration (CIPHERA_PUBLIC_IP, \
         CIPHERA_PUBLIC_IP6), et il ne se renomme ni ne se met en drainage.",
    )
}

/// `DELETE /api/servers/{id}` : revocation.
async fn revoke(
    State(state): State<AppState>,
    auth: Admin,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    body: Result<Json<RevokeServer>, JsonRejection>,
) -> Result<Response, ApiError> {
    let actor = owner_only(&auth)?;
    let Json(input) = body.map_err(|_| {
        ApiError::new(
            422,
            "validation_failed",
            "Mot de passe requis pour révoquer un serveur.",
        )
    })?;
    let id = parse_id(&id)?;
    // Controles avant le step-up (aucun essai consomme) ; refaits sous
    // verrou par `servers::revoke`.
    let found: Option<(bool, bool)> =
        sqlx::query_as("SELECT kind = 'local', revoked_at IS NOT NULL FROM servers WHERE id = $1")
            .bind(id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| internal("lecture du serveur", e))?;
    match found {
        None => return Err(server_not_found()),
        Some((true, _)) => return Err(manage_error(ManageError::LocalServer)),
        Some((_, true)) => return Err(manage_error(ManageError::Revoked)),
        Some(_) => {}
    }
    {
        let mut conn = state
            .db
            .acquire()
            .await
            .map_err(|e| internal("connexion a la base", e))?;
        let hosted = servers::hosted_names(&mut conn, ServerId(id))
            .await
            .map_err(|e| internal("environnements du serveur", e))?;
        if !hosted.is_empty() {
            return Err(has_environments(&hosted));
        }
        let databases = crate::domain::databases::ops::names_on(&mut conn, id)
            .await
            .map_err(|e| internal("bases du serveur", e))?;
        if !databases.is_empty() {
            return Err(has_databases(&databases));
        }
    }
    let proof = match step_up::verify(
        &state,
        &auth.user,
        ip,
        input.password,
        input.code,
        "server.revoke.failure",
    )
    .await?
    {
        StepUp::Verified(proof) => proof,
        StepUp::Limited(response) => return Ok(response),
    };
    // Code consomme et tentatives validees d'abord, dans leur transaction
    // (un code rejoue est refuse ici, sans rien revoquer) ; la revocation a
    // la sienne, qui deconnecte l'agent apres validation.
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| internal("transaction de revocation", e))?;
    proof.commit(&mut tx).await?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction de revocation", e))?;
    match servers::revoke(
        &state.db,
        Some(&state.agents),
        ServerId(id),
        Some(actor),
        "server.revoke",
    )
    .await
    {
        Ok(Revocation::Revoked) => Ok(StatusCode::NO_CONTENT.into_response()),
        Ok(Revocation::AlreadyRevoked) => Err(manage_error(ManageError::Revoked)),
        Err(e) => Err(manage_error(e)),
    }
}

/// Noms separes par des virgules : 10 au plus, puis leur nombre.
fn shown_names(names: &[String]) -> String {
    const SHOWN: usize = 10;
    let mut list = names
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > SHOWN {
        list.push_str(&format!(" et {} autre(s)", names.len() - SHOWN));
    }
    list
}

/// 409 `server_has_databases` : noms des bases placees sur le serveur (10
/// au plus, puis leur nombre ; D10).
fn has_databases(names: &[String]) -> ApiError {
    let list = shown_names(names);
    ApiError::new(
        409,
        "server_has_databases",
        format!(
            "Ce serveur porte encore des bases de données : {list}. Supprimez-les avant de le \
             révoquer."
        ),
    )
}

/// 409 `server_has_environments` : noms `projet/environnement` (10 au
/// plus, puis leur nombre).
fn has_environments(names: &[String]) -> ApiError {
    let list = shown_names(names);
    ApiError::new(
        409,
        "server_has_environments",
        format!(
            "Ce serveur héberge encore des environnements : {list}. Déplacez-les ou \
             supprimez-les avant de le révoquer."
        ),
    )
}

/// `GET /api/servers/{id}/environments`
async fn environments(
    State(state): State<AppState>,
    _auth: Require<res::Servers, lvl::Read>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    server_exists(&state, id).await?;
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| internal("connexion a la base", e))?;
    let hosted = envs::hosted(&mut conn, id)
        .await
        .map_err(|e| internal("environnements du serveur", e))?;
    let list: Vec<ServerEnvironment> = hosted
        .into_iter()
        .map(|h| ServerEnvironment {
            project_id: h.project_id.to_string(),
            project: h.project,
            environment: h.environment,
            moving: h.moving,
        })
        .collect();
    Ok(Json(list).into_response())
}

// --- Actions serveur ------------------------------------------------------

/// Actions rendues au plus par l'historique.
const MAX_OPS: i64 = 50;

fn op_not_found() -> ApiError {
    ApiError::new(404, "not_found", "Action introuvable.")
}

pub(super) fn op_error(e: OpError) -> ApiError {
    let conflict = |code, message: &str| ApiError::new(409, code, message);
    match e {
        OpError::NotFound => server_not_found(),
        OpError::Revoked => manage_error(ManageError::Revoked),
        OpError::LocalServer => conflict(
            "local_server",
            "Le serveur local fait tourner le panneau : il n'a pas d'assistant root, ces actions \
             ne s'y font pas depuis le panneau.",
        ),
        OpError::Offline => conflict(
            "agent_offline",
            "L'agent de ce serveur n'est pas connecté : réessayez quand le serveur est en ligne.",
        ),
        OpError::Outdated => conflict(
            "agent_outdated",
            "L'agent de ce serveur est trop ancien pour recevoir des actions signées : mettez \
             Ciphera à jour sur ce serveur.",
        ),
        OpError::InProgress => conflict(
            "op_in_progress",
            "Une action est déjà en cours sur ce serveur : attendez son issue.",
        ),
        OpError::AlreadyOnVersion => conflict(
            "already_on_version",
            "L'agent de ce serveur rapporte déjà cette version : rien à mettre à jour.",
        ),
        OpError::SignerUnavailable => conflict(
            "ops_signer_unavailable",
            crate::agents::opsign::OPS_SIGNER_UNAVAILABLE,
        ),
        OpError::RenewalUnavailable => conflict(
            "renewal_unavailable",
            "Le renouvellement des certificats n'est pas disponible sur cette instance (lien \
             agents non démarré).",
        ),
        OpError::CertificateUnknown => conflict(
            "agent_certificate_unknown",
            "Le certificat présenté par cet agent n'est pas connu du panneau : reconnectez \
             l'agent puis réessayez.",
        ),
        OpError::Busy => conflict(
            "agent_busy",
            "L'agent de ce serveur est occupé : réessayez dans un instant.",
        ),
        OpError::Db(e) => internal("actions serveur", e),
        OpError::Sign(e) => internal("signature d'une action serveur", e),
    }
}

fn op_kind(kind: ServerOpKind) -> OpKind {
    match kind {
        ServerOpKind::Reboot => OpKind::Reboot,
        ServerOpKind::SystemUpdate => OpKind::SystemUpdate,
        ServerOpKind::AgentUpdate => OpKind::AgentUpdate,
        ServerOpKind::SshKeys => OpKind::SshKeys,
        ServerOpKind::ResetRootPassword => OpKind::ResetRootPassword,
        ServerOpKind::RenewCert => OpKind::RenewCert,
    }
}

/// Action demandee : ordre pour le noeud, ou renouvellement du certificat
/// (`None`).
fn requested(input: &NewServerOp) -> Result<Option<proto::ServerOp>, ApiError> {
    let invalid = |message: &str| ApiError::new(422, "validation_failed", message);
    if input.kind != ServerOpKind::AgentUpdate && input.version.is_some() {
        return Err(invalid(
            "La version ne se donne que pour la mise à jour de l'agent.",
        ));
    }
    Ok(Some(match input.kind {
        ServerOpKind::Reboot => proto::ServerOp::Reboot,
        ServerOpKind::SystemUpdate => proto::ServerOp::SystemUpdate,
        ServerOpKind::ResetRootPassword => proto::ServerOp::ResetRootPassword,
        ServerOpKind::AgentUpdate => {
            let version = input
                .version
                .as_deref()
                .filter(|v| ops::valid_version(v))
                .ok_or_else(|| {
                    invalid("Version attendue au format vX.Y.Z (par exemple v0.3.0).")
                })?;
            proto::ServerOp::AgentUpdate {
                version: version.to_string(),
            }
        }
        ServerOpKind::RenewCert => return Ok(None),
        ServerOpKind::SshKeys => {
            return Err(invalid(
                "Les clés SSH se déposent depuis l'onglet Clés SSH du serveur.",
            ));
        }
    }))
}

/// `POST /api/servers/{id}/ops`
async fn start_op(
    State(state): State<AppState>,
    auth: Require<res::Servers, lvl::Admin>,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    body: Result<Json<NewServerOp>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(input) = body
        .map_err(|_| ApiError::new(422, "validation_failed", "Action et mot de passe requis."))?;
    let server = ServerId(parse_id(&id)?);
    // Mot de passe root : proprietaire seulement ; la tentative est auditee.
    if input.kind == ServerOpKind::ResetRootPassword && auth.role != Role::Owner {
        ops::audit(
            &state.db,
            auth.user.id,
            "server.op.forbidden",
            json!({
                "server_id": server,
                "kind": OpKind::ResetRootPassword.as_str(),
                "ip": ip.to_string(),
            }),
        )
        .await
        .map_err(|e| internal("audit d'une action serveur refusee", e))?;
        return Err(forbidden());
    }
    let order = requested(&input)?;
    let kind = op_kind(input.kind);
    let version = match &order {
        Some(proto::ServerOp::AgentUpdate { version }) => Some(version.as_str()),
        _ => None,
    };
    // Controles avant le step-up : une demande refusee ne coute aucun essai.
    ops::check(&state, server, kind, version)
        .await
        .map_err(op_error)?;
    let proof = match step_up::verify(
        &state,
        &auth.user,
        ip,
        input.password,
        input.code,
        "server.op.failure",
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
        .map_err(|e| internal("transaction d'action serveur", e))?;
    proof.commit(&mut tx).await?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction d'action serveur", e))?;
    let op_id = match order {
        Some(op) => ops::start(&state, server, auth.user.id, op).await,
        None => ops::renew_cert(&state, server, auth.user.id).await,
    }
    .map_err(op_error)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(CreatedServerOp {
            op_id: op_id.to_string(),
        }),
    )
        .into_response())
}

/// Ligne `server_ops` rendue par l'API.
#[derive(sqlx::FromRow)]
struct OpRow {
    id: Uuid,
    server_id: Uuid,
    kind: String,
    status: String,
    detail: Option<String>,
    version: Option<String>,
    actor_id: Option<Uuid>,
    created_at: String,
    finished_at: Option<String>,
    reported_by_server: bool,
}

fn op_select(filter: &str) -> String {
    format!(
        "SELECT id, server_id, kind, status, detail, version, actor_id, \
                to_char(created_at AT TIME ZONE 'UTC', {TS}) AS created_at, \
                to_char(finished_at AT TIME ZONE 'UTC', {TS}) AS finished_at, \
                reported_by_server \
         FROM server_ops WHERE {filter}"
    )
}

/// Etat d'une action (`server_ops.status`, contrainte CHECK de la table).
fn op_status(status: &str) -> ServerOpStatus {
    match status {
        "sent" => ServerOpStatus::Sent,
        "done" => ServerOpStatus::Done,
        "refused" => ServerOpStatus::Refused,
        "failed" => ServerOpStatus::Failed,
        _ => ServerOpStatus::NoReply,
    }
}

fn to_operation(r: OpRow) -> ServerOperation {
    let kind = match OpKind::parse(&r.kind) {
        Some(OpKind::Reboot) => ServerOpKind::Reboot,
        Some(OpKind::SystemUpdate) => ServerOpKind::SystemUpdate,
        Some(OpKind::AgentUpdate) => ServerOpKind::AgentUpdate,
        Some(OpKind::SshKeys) => ServerOpKind::SshKeys,
        Some(OpKind::ResetRootPassword) => ServerOpKind::ResetRootPassword,
        // Contrainte CHECK de la table : aucun autre genre.
        Some(OpKind::RenewCert) | None => ServerOpKind::RenewCert,
    };
    let status = op_status(&r.status);
    ServerOperation {
        id: r.id.to_string(),
        server_id: r.server_id.to_string(),
        kind,
        status,
        detail: r.detail,
        version: r.version,
        actor_id: r.actor_id.map(|a| a.to_string()),
        created_at: r.created_at,
        finished_at: r.finished_at,
        reported_by_server: r.reported_by_server,
        root_password: None,
    }
}

async fn server_exists(state: &AppState, id: Uuid) -> Result<(), ApiError> {
    let found: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM servers WHERE id = $1)")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .map_err(|e| internal("lecture du serveur", e))?;
    if found {
        Ok(())
    } else {
        Err(server_not_found())
    }
}

/// `GET /api/servers/{id}/ops`
async fn list_ops(
    State(state): State<AppState>,
    _auth: Require<res::Servers, lvl::Read>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    server_exists(&state, id).await?;
    let sql = op_select("server_id = $1 ORDER BY created_at DESC, id LIMIT $2");
    let found = sqlx::query_as::<_, OpRow>(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(MAX_OPS)
        .fetch_all(&state.db)
        .await
        .map_err(|e| internal("historique des actions serveur", e))?;
    let list: Vec<ServerOperation> = found.into_iter().map(to_operation).collect();
    Ok(Json(list).into_response())
}

/// `GET /api/servers/{id}/ops/{opId}`
async fn get_op(
    State(state): State<AppState>,
    auth: Require<res::Servers, lvl::Read>,
    ClientIp(ip): ClientIp,
    Path((id, op_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let op_id = Uuid::parse_str(&op_id).map_err(|_| op_not_found())?;
    let sql = op_select("id = $1 AND server_id = $2");
    let found = sqlx::query_as::<_, OpRow>(sqlx::AssertSqlSafe(sql))
        .bind(op_id)
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| internal("lecture d'une action serveur", e))?
        .ok_or_else(op_not_found)?;
    let mut operation = to_operation(found);
    if operation.kind == ServerOpKind::ResetRootPassword && operation.status == ServerOpStatus::Done
    {
        // Une seule fois, au seul compte qui l'a demande ; efface ensuite.
        // Lecture auditee (sans le secret) avant d'etre rendue ; audit
        // impossible : le mot de passe est remis en garde, pas rendu.
        // Role relu a chaque requete : un demandeur qui n'est plus
        // proprietaire ne le recoit pas (et ne le consomme pas).
        let password = (auth.role == Role::Owner)
            .then(|| state.root_passwords.take(op_id, auth.user.id))
            .flatten();
        if let Some(password) = password {
            let audited = ops::audit(
                &state.db,
                auth.user.id,
                "server.op.root_password.read",
                json!({ "server_id": id, "op_id": op_id, "ip": ip.to_string() }),
            )
            .await;
            if let Err(e) = audited {
                state
                    .root_passwords
                    .put(op_id, Some(auth.user.id), password);
                return Err(internal("audit de la lecture du mot de passe root", e));
            }
            operation.root_password = Some(password);
        }
    }
    let mut res = Json(operation).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

// --- Jetons de jonction ---------------------------------------------------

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
    // Sans cle des ordres, l'enrolement ne rendrait pas `ops_public_key` :
    // le serveur refuserait toute action jusqu'a un nouvel enrolement.
    if state.ops_signer.is_none() {
        return Err(op_error(OpError::SignerUnavailable));
    }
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
    let command = Zeroizing::new(enroll::install_command(&state.cfg.release_base_url));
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
