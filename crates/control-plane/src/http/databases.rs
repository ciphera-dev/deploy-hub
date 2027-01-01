//! Bases de donnees managees (v0.2, tranche 3, tache 10) :
//! `GET|POST /api/databases`, `GET /api/databases/engines`,
//! `GET|PATCH|DELETE /api/databases/{id}`,
//! `POST /api/databases/{id}/restart`, `POST /api/databases/{id}/update` ;
//! tache 11 : `POST /api/databases/{id}/credentials` (revelation apres
//! confirmation renforcee), `POST /api/databases/{id}/rotate`,
//! `PUT /api/databases/{id}/replicas` ; tache 18 : `POST
//! /api/databases/{id}/ops/retry` (« Relancer » une operation sans accuse).
//!
//! - Droits (D1) : lecture `Databases` lecture ; creation, stockage,
//!   redemarrage, mise a jour d'image, replicas, rotation et revelation
//!   (avec confirmation renforcee) `Databases` ecriture ; suppression
//!   `Databases` administration et confirmation renforcee `{ confirm_name,
//!   password, code? }`. Les refus de fond (base introuvable, nom different)
//!   passent avant la confirmation : ils ne coutent aucun essai.
//! - Les fonctions du store qui verrouillent (`create`, `lock`,
//!   `set_storage`) sont appelees dans une transaction ouverte ici ; la base
//!   est verrouillee avant tout environnement.
//! - Aucune reponse (hors `credentials`), aucun journal et aucun audit ne
//!   contient de mot de passe. Les erreurs du domaine (`DbError`) donnent des
//!   `ApiError` a message fixe : jamais le texte de sqlx. Audits
//!   `database.create`, `database.update` et `database.credentials.reveal`
//!   ici ; `database.restart`, `database.rotate`, `database.update_image`,
//!   `database.replicas` et `database.delete` par le domaine, dans la
//!   transaction du geste (revue Q10, I1) ; `*.failure` par la confirmation.

use std::collections::HashMap;

use api_types::databases::{
    DatabaseCredentials, DatabaseLinkView, DatabaseServer, DatabaseView, DeleteDatabaseBody,
    EngineView, LinkBody, NewDatabaseBody, ReplicaCredentials, ReplicaView, ReplicasBody,
    RevealBody, RotationStarted, UpdateDatabaseBody,
};
use api_types::projects::NewProjectDatabase;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::json;
use shared::databases::{
    self as catalog, Account, Engine, STORAGE_CHOICES_GB, STORAGE_WARN_PERCENT, account_name,
    image_for,
};
use shared::error::ApiError;
use shared::ids::ServerId;
use sqlx::PgConnection;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::client_ip::ClientIp;
use super::environments::server_refusal;
use crate::auth::internal;
use crate::auth::step_up::{self, StepUp};
use crate::authz::{Level, Require, Resource, Role, allowed, lvl, res};
use crate::domain::databases::{Database, DbError, NewDatabase, link, ops, store};
use crate::domain::variables as vars;
use crate::state::AppState;

const MAX_BODY: usize = 4 * 1024;

/// Octets d'un Go (decimal) pour l'etat « stockage presque plein ».
const BYTES_PER_GB: u128 = 1_000_000_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/databases", get(list).post(create))
        .route("/api/databases/engines", get(engines))
        .route("/api/databases/{id}", get(one).patch(update).delete(delete))
        .route("/api/databases/{id}/restart", post(restart))
        .route("/api/databases/{id}/update", post(update_image))
        .route("/api/databases/{id}/credentials", post(reveal))
        .route("/api/databases/{id}/rotate", post(rotate))
        .route("/api/databases/{id}/replicas", put(replicas))
        .route("/api/databases/{id}/link", put(link).delete(unlink))
        .route("/api/databases/{id}/ops/retry", post(retry_op))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

fn invalid(message: &str) -> ApiError {
    ApiError::new(422, "validation_failed", message)
}

fn not_found() -> ApiError {
    ApiError::new(404, "database_not_found", "Base de données introuvable.")
}

fn parse_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| not_found())
}

/// Erreur d'API d'un refus ou d'une panne du domaine. Les pannes (base du
/// plan de controle, coffre, generateur) donnent 500 : le journal ne recoit
/// que le texte fixe de `DbError` (jamais celui de sqlx).
fn db_error(context: &str, e: DbError) -> ApiError {
    let conflict = |code: &'static str, message: &str| ApiError::new(409, code, message);
    let unprocessable = |code: &'static str, message: &str| ApiError::new(422, code, message);
    match e {
        DbError::NotFound => not_found(),
        DbError::InvalidName => unprocessable(
            "invalid_name",
            "Nom invalide : 2 à 31 caractères, lettres minuscules, chiffres et tirets, \
             commençant par une lettre ; les noms réservés des moteurs et de Ciphera, et ceux \
             qui finissent par « -r » suivi de chiffres (adresses des réplicas), sont refusés.",
        ),
        DbError::NameTaken => conflict("name_taken", "Ce nom de base est déjà utilisé."),
        DbError::UnknownVersion => unprocessable(
            "unknown_version",
            "Cette version n'est pas proposée pour ce moteur.",
        ),
        DbError::InvalidStorage => unprocessable(
            "invalid_storage",
            "Stockage proposé : 10, 20, 50, 100 ou 200 Go.",
        ),
        DbError::StorageShrink => unprocessable(
            "storage_shrink",
            "Le stockage d'une base ne peut qu'augmenter.",
        ),
        DbError::Server(r) => server_refusal(r),
        DbError::AgentOutdated => conflict(
            "agent_outdated",
            "L'agent de ce serveur est trop ancien (ou ne s'est jamais connecté) : mettez-le \
             à jour pour y créer une base.",
        ),
        DbError::ReplicasUnsupported => unprocessable(
            "replicas_unsupported",
            "Les réplicas ne sont proposés que pour PostgreSQL.",
        ),
        DbError::TooManyReplicas => {
            unprocessable("too_many_replicas", "3 réplicas au plus par base.")
        }
        DbError::OpPending => conflict(
            "op_pending",
            "Une opération est en cours sur cette base : attendez sa fin.",
        ),
        DbError::NoPendingOp => conflict(
            "no_pending_op",
            "Aucune opération n'attend l'agent sur cette base.",
        ),
        DbError::AgentOffline => conflict(
            "agent_offline",
            "L'agent de ce serveur est hors ligne : l'opération repartira à sa reconnexion.",
        ),
        DbError::OpAbandoned => conflict(
            "op_abandoned",
            "L'opération ne pouvait pas être renvoyée : elle est close en échec.",
        ),
        DbError::RetryTooSoon => ApiError::new(
            429,
            "retry_too_soon",
            "L'opération vient d'être renvoyée : attendez 30 secondes avant de relancer.",
        ),
        DbError::OtherServer => conflict(
            "database_other_server",
            "Cet environnement est sur un autre serveur que la base.",
        ),
        DbError::MoveInProgress => conflict(
            "move_in_progress",
            "Un déplacement de cet environnement est en cours.",
        ),
        DbError::VariableExists => conflict(
            "variable_exists",
            "Une variable de ce nom existe déjà dans cet environnement.",
        ),
        DbError::VariableManaged => conflict(
            "variable_managed_by_database",
            "Cette variable est gérée par une base de données.",
        ),
        DbError::EnvironmentHasDatabase => conflict(
            "environment_has_database",
            "Cet environnement est relié à une base de données.",
        ),
        DbError::EnvironmentNotFound => ApiError::new(
            404,
            "environment_not_found",
            "Environnement introuvable dans ce projet.",
        ),
        DbError::InvalidVariable => unprocessable(
            "invalid_variable",
            "Nom de variable invalide : majuscules, chiffres et _ (128 au plus), sans chiffre en tête.",
        ),
        DbError::AlreadyLinked => conflict(
            "already_linked",
            "Cette base est déjà reliée à un environnement : déliez-la d'abord.",
        ),
        DbError::TooManyLinks => conflict(
            "too_many_databases",
            "8 bases au plus peuvent être reliées à un même environnement.",
        ),
        DbError::VariablesTooLarge => unprocessable(
            "variables_too_large",
            "Les variables de ce projet dépasseraient leurs plafonds avec cette base.",
        ),
        e @ (DbError::Seal | DbError::Rng | DbError::Db(_)) => internal(context, e),
    }
}

fn sql(context: &str) -> impl FnOnce(sqlx::Error) -> ApiError + '_ {
    move |e| db_error(context, DbError::Db(e))
}

/// Noms des serveurs `ids`.
async fn server_names(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> sqlx::Result<HashMap<Uuid, String>> {
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, name FROM servers WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(conn)
            .await?;
    Ok(rows.into_iter().collect())
}

/// Stockage presque plein : `STORAGE_WARN_PERCENT` % ou plus de la taille
/// indicative.
fn storage_warning(used: Option<u64>, storage_gb: u32) -> bool {
    used.is_some_and(|used| {
        u128::from(used) * 100
            >= u128::from(storage_gb) * BYTES_PER_GB * u128::from(STORAGE_WARN_PERCENT)
    })
}

/// Vue d'une base (jamais de secret).
fn view(state: &AppState, db: Database, server_name: String) -> DatabaseView {
    let storage_gb = u32::try_from(db.storage_gb).unwrap_or(0);
    let used_bytes = db.used_bytes.and_then(|b| u64::try_from(b).ok());
    let update_available = image_for(db.engine, &db.version).is_some_and(|i| i != db.image);
    DatabaseView {
        id: db.id.to_string(),
        host: catalog::host(&db.name),
        port: db.engine.port(),
        user: account_name(&db.name, Account::App),
        replicas: db
            .replicas
            .iter()
            .map(|r| ReplicaView {
                index: r.index,
                host: catalog::replica_host(&db.name, r.index),
                state: r.state.as_str().to_owned(),
            })
            .collect(),
        name: db.name,
        engine: db.engine.as_str().to_owned(),
        version: db.version,
        server: DatabaseServer {
            id: db.server_id.to_string(),
            name: server_name,
            online: state.agents.is_connected(ServerId(db.server_id)),
        },
        storage_gb,
        used_bytes,
        storage_warning: storage_warning(used_bytes, storage_gb),
        connections: db.connections.and_then(|c| u32::try_from(c).ok()),
        max_connections: db.engine.max_connections(),
        state: db.state.as_str().to_owned(),
        state_message: db.state_message,
        link: db.link.map(|l| DatabaseLinkView {
            project_id: l.project_id.to_string(),
            project: l.project,
            environment: l.environment,
            variable: l.variable,
        }),
        pending_op_since: db.pending_op.as_ref().map(|o| rfc3339(o.requested_at)),
        pending_op_sent_at: db.pending_op.as_ref().and_then(|o| o.sent_at).map(rfc3339),
        pending_op: db.pending_op.map(|o| o.kind.as_str().to_owned()),
        update_available,
        auto_created: db.auto_created,
        created_at: rfc3339(db.created_at),
    }
}

fn rfc3339(t: jiff::Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Vue de la base `id` lue maintenant (404 si elle n'existe plus).
async fn read_view(
    state: &AppState,
    conn: &mut PgConnection,
    id: Uuid,
) -> Result<DatabaseView, ApiError> {
    let db = store::get(conn, id)
        .await
        .map_err(sql("lecture d'une base"))?
        .ok_or_else(not_found)?;
    let mut names = server_names(conn, &[db.server_id])
        .await
        .map_err(sql("serveur d'une base"))?;
    let name = names.remove(&db.server_id).unwrap_or_default();
    Ok(view(state, db, name))
}

async fn audit(
    conn: &mut PgConnection,
    actor: Uuid,
    action: &str,
    detail: serde_json::Value,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, $3, 'database', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(detail)
    .execute(conn)
    .await
    .map_err(sql("audit des bases"))?;
    Ok(())
}

async fn acquire(state: &AppState) -> Result<sqlx::pool::PoolConnection<sqlx::Postgres>, ApiError> {
    state.db.acquire().await.map_err(sql("connexion a la base"))
}

/// `GET /api/databases`
async fn list(
    State(state): State<AppState>,
    _auth: Require<res::Databases, lvl::Read>,
) -> Result<Response, ApiError> {
    let mut conn = acquire(&state).await?;
    let all = store::list(&mut conn)
        .await
        .map_err(sql("liste des bases"))?;
    let servers: Vec<Uuid> = all.iter().map(|d| d.server_id).collect();
    let names = server_names(&mut conn, &servers)
        .await
        .map_err(sql("serveurs des bases"))?;
    let out: Vec<DatabaseView> = all
        .into_iter()
        .map(|d| {
            let name = names.get(&d.server_id).cloned().unwrap_or_default();
            view(&state, d, name)
        })
        .collect();
    Ok(Json(out).into_response())
}

/// `GET /api/databases/engines`
async fn engines(_auth: Require<res::Databases, lvl::Read>) -> Json<Vec<EngineView>> {
    Json(
        Engine::ALL
            .into_iter()
            .map(|e| EngineView {
                engine: e.as_str().to_owned(),
                label: e.label().to_owned(),
                versions: e.versions().iter().map(|v| v.version.to_owned()).collect(),
                replicas: e.supports_replicas(),
                default_variable: e.default_variable().to_owned(),
            })
            .collect(),
    )
}

/// `GET /api/databases/{id}`
async fn one(
    State(state): State<AppState>,
    _auth: Require<res::Databases, lvl::Read>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let mut conn = acquire(&state).await?;
    Ok(Json(read_view(&state, &mut conn, id).await?).into_response())
}

/// `POST /api/databases`
async fn create(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    body: Result<Json<NewDatabaseBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(input) = body.map_err(|_| invalid("Requête invalide."))?;
    let engine = Engine::parse(&input.engine).ok_or_else(unknown_engine)?;
    // Relier ecrit une variable : droit `Variables` ecriture en plus, verifie
    // avant tout (rien n'est cree sans lui).
    if input.link.is_some() && !may_link(auth.role) {
        return Err(link_forbidden());
    }
    let server = super::environments::parse_server(&input.server_id)?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(sql("transaction des bases"))?;
    let id = store::create(
        &mut tx,
        &state.secrets,
        NewDatabase {
            name: &input.name,
            engine,
            version: &input.version,
            server,
            storage_gb: input.storage_gb,
            auto_created: false,
            actor: auth.user.id,
        },
    )
    .await
    .map_err(|e| db_error("creation d'une base", e))?;
    audit(
        &mut tx,
        auth.user.id,
        "database.create",
        json!({
            "database_id": id,
            "name": input.name,
            "engine": engine.as_str(),
            "version": input.version,
            "server_id": server,
            "storage_gb": input.storage_gb,
            "auto_created": false,
        }),
    )
    .await?;
    // Lien dans la meme transaction : un refus annule aussi la creation.
    let linked = match &input.link {
        Some(body) => Some(link_in(&state, &mut tx, auth.user.id, id, &input.name, body).await?),
        None => None,
    };
    let view = read_view(&state, &mut tx, id).await?;
    tx.commit().await.map_err(sql("transaction des bases"))?;
    if let Some(linked) = linked {
        state.logs.invalidate(linked.project_id);
    }
    // Base creee : l'etat voulu part a l'agent, au mieux (sinon au prochain
    // `State`).
    push_after(&state, id).await;
    Ok((StatusCode::ACCEPTED, Json(view)).into_response())
}

/// Apres le commit : l'etat voulu part a l'agent, au mieux (sinon au
/// prochain `State`).
async fn push_after(state: &AppState, id: Uuid) {
    if let Err(e) = ops::push(state, id).await {
        tracing::warn!(database = %id, "etat voulu non envoye ({e}) : renvoye au prochain etat de l'agent");
    }
}

fn link_forbidden() -> ApiError {
    ApiError::new(
        403,
        "link_forbidden",
        "Relier ou délier une base écrit une variable de l'environnement : il faut aussi le droit de modifier les variables.",
    )
}

/// Relier ou delier ecrit une variable : `Variables` ecriture en plus de
/// `Databases` ecriture (D1 ; ops n'a que la lecture des variables).
fn may_link(role: Role) -> bool {
    allowed(role, Resource::Variables, Level::Write)
}

/// Environnement vise par un lien : projet (`404 not_found`), puis
/// environnement de ce projet (`404 environment_not_found`).
async fn link_target(conn: &mut PgConnection, body: &LinkBody) -> Result<Uuid, ApiError> {
    let project_not_found = || ApiError::new(404, "not_found", "Projet introuvable.");
    let project = Uuid::parse_str(&body.project_id).map_err(|_| project_not_found())?;
    let exists: Option<bool> = sqlx::query_scalar("SELECT true FROM projects WHERE id = $1")
        .bind(project)
        .fetch_optional(&mut *conn)
        .await
        .map_err(sql("lecture du projet"))?;
    if exists.is_none() {
        return Err(project_not_found());
    }
    vars::environment(conn, project, &body.environment)
        .await
        .map_err(sql("lecture de l'environnement"))?
        .ok_or_else(|| db_error("lien d'une base", DbError::EnvironmentNotFound))
}

/// Lien de la base `id` (nom `name`) selon `body`, et son audit
/// `database.link` (projet, environnement, nom de variable, remplacement ;
/// jamais de valeur), dans la transaction de l'appelant.
async fn link_in(
    state: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    id: Uuid,
    name: &str,
    body: &LinkBody,
) -> Result<link::Linked, ApiError> {
    let environment = link_target(conn, body).await?;
    let linked = link::link(
        conn,
        &state.secrets,
        id,
        environment,
        body.variable.as_deref(),
        body.replace,
        actor,
        state.clock.unix_secs(),
    )
    .await
    .map_err(|e| db_error("lien d'une base", e))?;
    if linked.changed {
        audit(
            conn,
            actor,
            "database.link",
            json!({
                "database_id": id,
                "name": name,
                "project_id": linked.project_id,
                "environment_id": environment,
                "environment": linked.environment,
                "variable": linked.variable,
                "replaced": linked.replaced,
            }),
        )
        .await?;
    }
    Ok(linked)
}

/// Bases creees au plus avec un projet (D11).
pub(super) const MAX_AUTO_DATABASES: usize = 5;

/// Essais d'un nom derive pris entre `unique_name` et l'insertion (course
/// avec une autre creation).
const AUTO_NAME_ATTEMPTS: usize = 3;

/// Base demandee avec un projet, validee par [`auto_plan`].
pub(super) struct AutoDatabase<'a> {
    engine: Engine,
    version: &'static str,
    variable: &'a str,
}

/// Creer et relier des bases avec un projet : `Databases` ecriture et
/// `Variables` ecriture (D11).
pub(super) fn may_auto_create(role: Role) -> bool {
    allowed(role, Resource::Databases, Level::Write) && may_link(role)
}

pub(super) fn databases_forbidden() -> ApiError {
    ApiError::new(
        403,
        "databases_forbidden",
        "Créer une base avec le projet demande aussi les droits de modifier les bases et les variables.",
    )
}

/// `databases` de la creation d'un projet : [`MAX_AUTO_DATABASES`] au plus,
/// moteur et version du catalogue (defaut : la plus recente), variables
/// valides, distinctes et absentes de `variables` (`taken`).
pub(super) fn auto_plan<'a>(
    wanted: &'a [NewProjectDatabase],
    taken: &[&str],
) -> Result<Vec<AutoDatabase<'a>>, ApiError> {
    if wanted.len() > MAX_AUTO_DATABASES {
        return Err(invalid(&format!(
            "{MAX_AUTO_DATABASES} bases au plus à la création du projet."
        )));
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::with_capacity(wanted.len());
    for w in wanted {
        let engine = Engine::parse(&w.engine).ok_or_else(unknown_engine)?;
        let version = match &w.version {
            None => engine.versions().first().map(|v| v.version),
            Some(v) => engine
                .versions()
                .iter()
                .find(|c| c.version == v)
                .map(|c| c.version),
        }
        .ok_or_else(|| db_error("bases du projet", DbError::UnknownVersion))?;
        if !vars::valid_key(&w.variable) {
            return Err(db_error("bases du projet", DbError::InvalidVariable));
        }
        if seen.contains(&w.variable.as_str()) {
            return Err(invalid(&format!(
                "Variable {} demandée pour deux bases.",
                w.variable
            )));
        }
        if taken.contains(&w.variable.as_str()) {
            return Err(ApiError::new(
                422,
                "database_variable_conflict",
                format!(
                    "{} est à la fois une variable saisie et celle d'une base créée : choisissez l'une ou l'autre.",
                    w.variable
                ),
            ));
        }
        seen.push(&w.variable);
        out.push(AutoDatabase {
            engine,
            version,
            variable: &w.variable,
        });
    }
    Ok(out)
}

fn unknown_engine() -> ApiError {
    ApiError::new(
        422,
        "unknown_engine",
        "Moteur inconnu : postgresql, mysql, mariadb, mongodb ou redis.",
    )
}

/// Point de reprise de [`create_auto`] : un nom pris par une creation
/// concurrente n'annule pas la transaction du projet.
async fn savepoint(conn: &mut PgConnection, sql_text: &'static str) -> Result<(), ApiError> {
    sqlx::query(sql_text)
        .execute(conn)
        .await
        .map_err(sql("point de reprise des bases"))?;
    Ok(())
}

/// Cree et relie les bases `plan` du projet `project` (nom `project_name`)
/// a son environnement `environment` (`production`), dans la transaction de
/// la creation du projet : serveur de l'environnement, 10 Go, nom
/// `unique_name(derived_name(projet))` (reessaye sur `NameTaken`),
/// `auto_created`, audits `database.create` (`auto: true`) et
/// `database.link`. Un refus annule toute la creation. Rend les
/// identifiants et les vues ; chaque base est a pousser a l'agent apres le
/// commit ([`push_created`]).
#[allow(clippy::too_many_arguments)]
pub(super) async fn create_auto(
    state: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    project: Uuid,
    project_name: &str,
    environment: Uuid,
    environment_name: &str,
    plan: &[AutoDatabase<'_>],
) -> Result<Vec<(Uuid, DatabaseView)>, ApiError> {
    if plan.is_empty() {
        return Ok(Vec::new());
    }
    let server = crate::domain::environments::placed_server(conn, environment)
        .await
        .map_err(sql("serveur de la production"))?
        .ok_or_else(|| {
            ApiError::new(
                409,
                "no_server",
                "Aucun serveur ne peut accueillir la production et ses bases : ajoutez un serveur.",
            )
        })?;
    let base = catalog::derived_name(project_name);
    let storage_gb = STORAGE_CHOICES_GB[0];
    let mut views = Vec::with_capacity(plan.len());
    for p in plan {
        let mut attempt = 0;
        let (id, name) = loop {
            attempt += 1;
            let name = store::unique_name(conn, &base)
                .await
                .map_err(sql("nom d'une base"))?;
            savepoint(conn, "SAVEPOINT auto_database").await?;
            let created = store::create(
                conn,
                &state.secrets,
                NewDatabase {
                    name: &name,
                    engine: p.engine,
                    version: p.version,
                    server,
                    storage_gb,
                    auto_created: true,
                    actor,
                },
            )
            .await;
            match created {
                Ok(id) => {
                    savepoint(conn, "RELEASE SAVEPOINT auto_database").await?;
                    break (id, name);
                }
                Err(DbError::NameTaken) if attempt < AUTO_NAME_ATTEMPTS => {
                    savepoint(conn, "ROLLBACK TO SAVEPOINT auto_database").await?;
                }
                Err(e) => return Err(db_error("creation automatique d'une base", e)),
            }
        };
        audit(
            conn,
            actor,
            "database.create",
            json!({
                "database_id": id,
                "name": name,
                "engine": p.engine.as_str(),
                "version": p.version,
                "server_id": server,
                "storage_gb": storage_gb,
                "auto_created": true,
                "auto": true,
                "project_id": project,
            }),
        )
        .await?;
        link_in(
            state,
            conn,
            actor,
            id,
            &name,
            &LinkBody {
                project_id: project.to_string(),
                environment: environment_name.to_owned(),
                variable: Some(p.variable.to_owned()),
                replace: false,
            },
        )
        .await?;
        views.push((id, read_view(state, conn, id).await?));
    }
    Ok(views)
}

/// Apres le commit de la creation du projet : l'etat voulu de chaque base
/// part a l'agent, au mieux.
pub(super) async fn push_created(state: &AppState, ids: &[Uuid]) {
    for id in ids {
        push_after(state, *id).await;
    }
}

/// `PUT /api/databases/{id}/link`
async fn link(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    Path(id): Path<String>,
    body: Result<Json<LinkBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    if !may_link(auth.role) {
        return Err(link_forbidden());
    }
    let Json(input) = body.map_err(|_| invalid("Requête invalide."))?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(sql("transaction des bases"))?;
    let name = store::get(&mut tx, id)
        .await
        .map_err(sql("lecture d'une base"))?
        .ok_or_else(not_found)?
        .name;
    let linked = link_in(&state, &mut tx, auth.user.id, id, &name, &input).await?;
    let view = read_view(&state, &mut tx, id).await?;
    tx.commit().await.map_err(sql("transaction des bases"))?;
    if linked.changed {
        state.logs.invalidate(linked.project_id);
        // La base rattache l'environnement (et detache tout autre).
        push_after(&state, id).await;
    }
    Ok(Json(view).into_response())
}

/// `DELETE /api/databases/{id}/link`
async fn unlink(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    if !may_link(auth.role) {
        return Err(link_forbidden());
    }
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(sql("transaction des bases"))?;
    let unlinked = link::unlink(&mut tx, id, state.clock.unix_secs())
        .await
        .map_err(|e| db_error("delien d'une base", e))?;
    if let Some(u) = &unlinked {
        let name = store::get(&mut tx, id)
            .await
            .map_err(sql("lecture d'une base"))?
            .map(|d| d.name);
        audit(
            &mut tx,
            auth.user.id,
            "database.unlink",
            json!({
                "database_id": id,
                "name": name,
                "project_id": u.project_id,
                "environment_id": u.environment_id,
                "environment": u.environment,
                "variable": u.variable,
            }),
        )
        .await?;
    }
    tx.commit().await.map_err(sql("transaction des bases"))?;
    if let Some(u) = unlinked {
        state.logs.invalidate(u.project_id);
        // Etat voulu sans lien : l'agent detache aussitot les conteneurs de
        // l'environnement (D9).
        push_after(&state, id).await;
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `PATCH /api/databases/{id}`
async fn update(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    Path(id): Path<String>,
    body: Result<Json<UpdateDatabaseBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let Json(input) = body.map_err(|_| invalid("Requête invalide."))?;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(sql("transaction des bases"))?;
    let db = store::lock(&mut tx, id)
        .await
        .map_err(sql("verrou d'une base"))?
        .ok_or_else(not_found)?;
    store::set_storage(&mut tx, id, input.storage_gb)
        .await
        .map_err(|e| db_error("stockage d'une base", e))?;
    if i64::from(db.storage_gb) != i64::from(input.storage_gb) {
        audit(
            &mut tx,
            auth.user.id,
            "database.update",
            json!({
                "database_id": id,
                "name": db.name,
                "engine": db.engine.as_str(),
                "version": db.version,
                "server_id": db.server_id,
                "previous_storage_gb": db.storage_gb,
                "storage_gb": input.storage_gb,
            }),
        )
        .await?;
    }
    let view = read_view(&state, &mut tx, id).await?;
    tx.commit().await.map_err(sql("transaction des bases"))?;
    Ok(Json(view).into_response())
}

/// `POST /api/databases/{id}/restart` : audit `database.restart` ecrit par
/// le domaine, dans la transaction de l'operation.
async fn restart(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    ops::request_restart(&state, id, auth.user.id)
        .await
        .map_err(|e| db_error("redemarrage d'une base", e))?;
    accepted_view(&state, id).await
}

/// `POST /api/databases/{id}/update` : audit `database.update_image` ecrit
/// par le domaine, seulement quand l'image change.
async fn update_image(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    ops::update_image(&state, id, auth.user.id)
        .await
        .map_err(|e| db_error("mise a jour d'une base", e))?;
    accepted_view(&state, id).await
}

/// `202` et la vue de la base lue apres le geste.
async fn accepted_view(state: &AppState, id: Uuid) -> Result<Response, ApiError> {
    let mut conn = acquire(state).await?;
    let view = read_view(state, &mut conn, id).await?;
    Ok((StatusCode::ACCEPTED, Json(view)).into_response())
}

/// `POST /api/databases/{id}/rotate` : rotation du compte application (D7),
/// audit `database.rotate` ecrit par le domaine dans la transaction de
/// l'operation.
async fn rotate(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let op = ops::request_rotation(&state, id, auth.user.id)
        .await
        .map_err(|e| db_error("rotation d'une base", e))?;
    Ok((
        StatusCode::ACCEPTED,
        Json(RotationStarted {
            op_id: op.to_string(),
        }),
    )
        .into_response())
}

/// `POST /api/databases/{id}/ops/retry` : renvoie tout de suite l'operation
/// en attente (meme `op_id`) ; audit `database.op.retry` ecrit par le
/// domaine.
async fn retry_op(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    ops::retry_op(&state, id, auth.user.id)
        .await
        .map_err(|e| db_error("relance d'une operation de base", e))?;
    accepted_view(&state, id).await
}

/// `PUT /api/databases/{id}/replicas` : PostgreSQL, `MAX_REPLICAS` au plus
/// (D8) ; audit `database.replicas` ecrit par le domaine.
async fn replicas(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    Path(id): Path<String>,
    body: Result<Json<ReplicasBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let Json(input) = body.map_err(|_| invalid("Requête invalide."))?;
    ops::set_replicas(&state, id, input.count, auth.user.id)
        .await
        .map_err(|e| db_error("replicas d'une base", e))?;
    accepted_view(&state, id).await
}

/// Base (ou numero de base Redis) designee par l'URL du compte application.
fn database_of(engine: Engine, name: &str) -> String {
    match engine {
        Engine::Redis => "0".to_owned(),
        Engine::Postgresql | Engine::Mysql | Engine::Mariadb | Engine::Mongodb => {
            account_name(name, Account::App)
        }
    }
}

/// Identifiants du compte application de `db`, avec son mot de passe
/// (deplace ici, sans copie).
fn credentials(db: &Database, password: Zeroizing<String>) -> DatabaseCredentials {
    let host = catalog::host(&db.name);
    let url = catalog::connection_url(db.engine, &db.name, &password, &host);
    let replicas = db
        .replicas
        .iter()
        .map(|r| {
            let host = catalog::replica_host(&db.name, r.index);
            ReplicaCredentials {
                index: r.index,
                url: catalog::connection_url(db.engine, &db.name, &password, &host),
                host,
            }
        })
        .collect();
    DatabaseCredentials {
        user: account_name(&db.name, Account::App),
        password,
        host,
        port: db.engine.port(),
        database: database_of(db.engine, &db.name),
        url,
        replicas,
    }
}

/// `POST /api/databases/{id}/credentials` (D13) : `Databases` ecriture (D1)
/// et confirmation renforcee. Compte application seulement.
///
/// Ordre : base introuvable (404) et mot de passe absent (422) avant la
/// confirmation (aucun essai consomme) ; puis `step_up::verify` (essais
/// comptes, 429, echec audite `database.credentials.failure`) ; puis, dans
/// une transaction, la preuve, la lecture et le descellement du chiffre et
/// l'audit `database.credentials.reveal` (jamais la valeur) ; enfin, apres
/// le commit, la reponse `no-store`. Un chiffre illisible annule tout : ni
/// audit de revelation ni code du second facteur consomme (revue Q11, M1).
/// Aucun journal ne porte le mot de passe ni l'URL.
async fn reveal(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Write>,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    body: Result<Json<RevealBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let Json(input) = body.map_err(|_| invalid("Requête invalide."))?;
    let target = {
        let mut conn = acquire(&state).await?;
        let db = store::get(&mut conn, id)
            .await
            .map_err(sql("lecture d'une base"))?
            .ok_or_else(not_found)?;
        failure_target(&db)
    };
    let Some(password) = input.password else {
        return Err(ApiError::new(
            422,
            "password_required",
            "Mot de passe requis pour afficher les identifiants.",
        ));
    };
    let proof = match step_up::verify_for(
        &state,
        &auth.user,
        ip,
        password,
        input.code,
        "database.credentials.failure",
        &target,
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
        .map_err(sql("transaction de confirmation"))?;
    proof.commit(&mut tx).await?;
    let db = store::get(&mut tx, id)
        .await
        .map_err(sql("lecture d'une base"))?
        .ok_or_else(not_found)?;
    let sealed = store::app_password_sealed(&mut tx, id)
        .await
        .map_err(sql("lecture d'une base"))?
        .ok_or_else(not_found)?;
    // Descellement avant le commit (revue Q11, M1) : s'il echoue, la
    // transaction est annulee, ni l'audit `reveal` ni la preuve (code du
    // second facteur) ne sont enregistres. Le clair ne vit que dans des
    // `Zeroizing`, effaces avec la reponse.
    let password = store::open_app_password(&state.secrets, id, &sealed)
        .map_err(|e| db_error("identifiants d'une base", e))?;
    audit(
        &mut tx,
        auth.user.id,
        "database.credentials.reveal",
        json!({
            "database_id": id,
            "name": db.name,
            "engine": db.engine.as_str(),
            "server_id": db.server_id,
            "account": "app",
            "ip": ip.to_string(),
        }),
    )
    .await?;
    tx.commit()
        .await
        .map_err(sql("transaction de confirmation"))?;
    let mut res = Json(credentials(&db, password)).into_response();
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    Ok(res)
}

/// Base visee, reprise dans l'audit d'un echec de confirmation (revue Q11,
/// M2) : identifiant et nom, jamais de valeur secrete.
fn failure_target(db: &Database) -> serde_json::Map<String, serde_json::Value> {
    let mut target = serde_json::Map::new();
    target.insert("database_id".into(), json!(db.id));
    target.insert("name".into(), json!(db.name));
    target
}

/// `DELETE /api/databases/{id}`
async fn delete(
    State(state): State<AppState>,
    auth: Require<res::Databases, lvl::Admin>,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    body: Result<Json<DeleteDatabaseBody>, JsonRejection>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let Json(input) = body.map_err(|_| invalid("Mot de passe requis pour confirmer."))?;
    // Refus de fond avant la confirmation : aucun essai consomme.
    let target = {
        let mut conn = acquire(&state).await?;
        let db = store::get(&mut conn, id)
            .await
            .map_err(sql("lecture d'une base"))?
            .ok_or_else(not_found)?;
        if input.confirm_name != db.name {
            return Err(ApiError::new(
                422,
                "confirm_name_mismatch",
                "Saisissez exactement le nom de la base pour confirmer sa suppression.",
            ));
        }
        failure_target(&db)
    };
    let proof = match step_up::verify_for(
        &state,
        &auth.user,
        ip,
        input.password,
        input.code,
        "database.delete.failure",
        &target,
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
        .map_err(sql("transaction de confirmation"))?;
    proof.commit(&mut tx).await?;
    tx.commit()
        .await
        .map_err(sql("transaction de confirmation"))?;
    ops::delete(&state, id, auth.user.id)
        .await
        .map_err(|e| db_error("suppression d'une base", e))?;
    Ok(StatusCode::ACCEPTED.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D11 : seuls les roles qui ecrivent les bases et les variables creent
    /// des bases avec un projet (ops ecrit les bases, pas les variables).
    #[test]
    fn auto_creation_needs_databases_and_variables_write() {
        assert!(may_auto_create(Role::Owner));
        assert!(may_auto_create(Role::Admin));
        assert!(may_auto_create(Role::Developer));
        assert!(!may_auto_create(Role::Ops));
        assert!(!may_auto_create(Role::Viewer));
    }

    #[test]
    fn auto_plan_picks_the_latest_version_by_default() {
        let wanted = [NewProjectDatabase {
            engine: "postgresql".into(),
            version: None,
            variable: "DATABASE_URL".into(),
        }];
        let plan = auto_plan(&wanted, &[]).unwrap();
        assert_eq!(plan[0].engine, Engine::Postgresql);
        assert_eq!(plan[0].version, Engine::Postgresql.versions()[0].version);
        assert_eq!(plan[0].variable, "DATABASE_URL");
        let conflict = auto_plan(&wanted, &["DATABASE_URL"]).err().unwrap();
        assert_eq!(conflict.code, "database_variable_conflict");
    }

    #[test]
    fn storage_warning_starts_at_85_percent() {
        assert!(!storage_warning(None, 10));
        assert!(!storage_warning(Some(8_499_999_999), 10));
        assert!(storage_warning(Some(8_500_000_000), 10));
        assert!(storage_warning(Some(u64::MAX), 200));
    }

    #[test]
    fn panics_of_the_domain_never_show_sqlx_text() {
        let e = db_error(
            "essai",
            DbError::Db(sqlx::Error::Protocol("detail interne".into())),
        );
        assert_eq!(e.status, 500);
        assert!(!format!("{e:?}").contains("detail interne"));
    }
}
