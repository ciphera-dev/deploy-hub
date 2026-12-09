//! Cles SSH publiques de l'instance et depot sur un serveur. Ciphera ne se
//! connecte jamais en SSH : il depose seulement les cles choisies dans un
//! bloc delimite de `/root/.ssh/authorized_keys` du noeud (assistant root,
//! ordre signe `ServerOp::SetSshKeys`), pour l'acces de secours de
//! l'administrateur.
//!
//! - `GET /api/ssh-keys` (`Servers` lecture) : cles (au plus
//!   [`MAX_INSTANCE_KEYS`]) avec les serveurs non revoques qui les portent.
//! - `POST /api/ssh-keys { name, public_key }` (`Servers` admin) : meme
//!   regle que l'assistant root (`shared::ssh_key::validate`, une seule
//!   source), apres retrait des espaces de bord. Refus 400 explicites :
//!   `private_key` (texte qui commence par `-----BEGIN`, reconnu avant toute
//!   autre regle, jamais recopie ni journalise), `key_too_long` (plus de
//!   1024 octets, ou corps plus grand que [`MAX_BODY`]), `invalid_key`
//!   (motif fixe, sans le texte recu). Nom : 1 a 64 caracteres, sans
//!   controle ni invisible (422). Sous verrou consultatif : au plus
//!   [`MAX_INSTANCE_KEYS`] cles (409 `too_many_keys`) et aucune empreinte en
//!   double (409 `duplicate_key` ; contrainte `UNIQUE` en filet). Audit
//!   `ssh_key.create`.
//! - `DELETE /api/ssh-keys/{id} { password, code? }` (`Servers` admin +
//!   step-up, echec audite `ssh_key.delete.failure`) : dans une transaction,
//!   cle verrouillee (`FOR UPDATE`), serveurs qui la portent lus **avant**
//!   la suppression (la cascade efface les associations), marqueur
//!   `servers.ssh_keys_resync_at` pose sur ces serveurs, suppression, audit
//!   `ssh_key.delete`. Rend `resync_server_ids` ; aucun ordre n'est envoye
//!   (le depot exige le proprietaire). Le marqueur est efface par un depot
//!   reussi demande apres la suppression (`agents::ops::record_result`).
//! - `PUT /api/servers/{id}/ssh-keys { key_ids, password, code? }`
//!   (proprietaire + step-up ; non-proprietaire : 403 audite
//!   `server.ssh_keys.forbidden`, echec du step-up `server.ssh_keys.failure`).
//!   Liste complete des cles du serveur (doublons ignores, au plus
//!   [`MAX_SERVER_KEYS`]). Controles de `agents::ops::check` avant le
//!   step-up (aucun essai consomme) puis refaits apres.
//!
//! **Ordre sur du depot** : association et action sont enregistrees dans
//! **une seule transaction** — cles lues `FOR SHARE` (une suppression
//! concurrente attend, puis voit l'association), ligne `server_ops` en
//! `sent` (`ops::record_sent` ; une autre action en cours echoue sur
//! l'index partiel `server_ops_one_in_progress` : 409 `op_in_progress`,
//! transaction annulee, **rien n'est enregistre**), remplacement de
//! `server_ssh_keys`, audits `server.op.ssh_keys` et
//! `server.ssh_keys.assign`. L'ordre n'est signe et envoye qu'apres la
//! validation. Envoi impossible (agent deconnecte entre-temps, file
//! pleine) : dans une transaction, l'action passe `failed` et
//! l'association precedente est remise (tant que l'action est `sent`,
//! aucun autre depot ne peut s'intercaler sur ce serveur) ; l'erreur est
//! rendue (409). L'association decrit donc les cles **demandees** pour le
//! serveur ; l'issue reelle (refus ou echec de l'assistant root) est celle
//! de l'action (`GET /api/servers/{id}/ops/{opId}`).

use std::collections::HashSet;

use api_types::servers::{
    AssignSshKeys, CreatedServerOp, DeleteSshKey, DeletedSshKey, NewSshKey, SshKey,
};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use serde_json::json;
use shared::error::ApiError;
use shared::ids::ServerId;
use shared::ssh_key;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::client_ip::ClientIp;
use super::servers::{op_error, server_not_found};
use super::settings::Admin;
use crate::agents::ops::{self, OpError, OpKind};
use crate::auth::internal;
use crate::auth::step_up::{self, StepUp};
use crate::authz::{Require, Role, forbidden, lvl, res};
use crate::state::AppState;

/// Cles au plus dans l'instance.
pub const MAX_INSTANCE_KEYS: i64 = 50;
/// Cles au plus deposees sur un serveur.
pub const MAX_SERVER_KEYS: usize = 20;
/// Longueur maximale (caracteres) du nom d'une cle (contrainte de la table).
pub const MAX_NAME_CHARS: usize = 64;
/// Corps admis : assez pour reconnaitre une cle privee ou une cle trop
/// longue collee par erreur et le dire explicitement.
const MAX_BODY: usize = 64 * 1024;

// Meme borne que le protocole (`ServerOp::SetSshKeys`) et la table.
const _: () = assert!(ssh_key::MAX_LEN == proto::MAX_SSH_KEY_LEN);
const _: () = assert!(MAX_SERVER_KEYS <= proto::MAX_SSH_KEYS);

/// Date en RFC 3339 (UTC, millisecondes).
const TS: &str = "'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/ssh-keys", get(list).post(create))
        .route("/api/ssh-keys/{id}", delete(remove))
        .route("/api/servers/{id}/ssh-keys", put(assign))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

fn key_not_found() -> ApiError {
    ApiError::new(404, "not_found", "Clé SSH introuvable.")
}

fn key_too_long() -> ApiError {
    ApiError::new(
        400,
        "key_too_long",
        "La clé publique dépasse 1024 octets : collez une seule ligne « type base64 \
         commentaire » (fichier .pub).",
    )
}

// --- Validation -------------------------------------------------------------

/// Nom d'une cle : espaces de bord retires, 1 a [`MAX_NAME_CHARS`]
/// caracteres, sans caractere de controle ni invisible.
fn clean_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    let count = name.chars().count();
    if count == 0 || count > MAX_NAME_CHARS {
        return Err(ApiError::new(
            422,
            "validation_failed",
            "Nom de la clé requis : 64 caractères au plus.",
        ));
    }
    if name
        .chars()
        .any(|c| ssh_key::forbidden_char(c) || shared::text::invisible(c))
    {
        return Err(ApiError::new(
            422,
            "validation_failed",
            "Le nom de la clé ne doit contenir ni retour à la ligne, ni caractère invisible.",
        ));
    }
    Ok(name.to_string())
}

/// Texte qui contient une cle privee, ou qu'elle soit : au debut
/// (`shared::ssh_key::looks_private`), apres un BOM ou un guillemet, ou en
/// milieu de ligne (dans le commentaire d'une cle publique). Plus large
/// que la regle commune, qui reste celle de l'assistant root.
fn contains_private_key(raw: &str) -> bool {
    const PEM_START: &str = "-----BEGIN";
    const PRIVATE: &str = concat!("PRIV", "ATE KEY");
    ssh_key::looks_private(raw) || raw.contains(PEM_START) || raw.contains(PRIVATE)
}

/// Caracteres de remplissage hangul : affiches comme un blanc, absents de
/// `shared::text::invisible`.
fn hangul_filler(c: char) -> bool {
    matches!(c, '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}')
}

/// Cle publique admise et son empreinte. Une cle privee est reconnue
/// d'abord ; aucun message ne recopie le texte recu. En plus de la regle
/// commune, le panneau refuse tout caractere invisible
/// (`shared::text::invisible`, comme pour le nom) : le commentaire est
/// affiche dans l'interface.
fn checked_key(raw: &str) -> Result<(String, String), ApiError> {
    if contains_private_key(raw) {
        return Err(ApiError::new(
            400,
            "private_key",
            "Ceci est une clé privée : elle ne doit jamais quitter votre poste. Collez la clé \
             publique (fichier .pub, une ligne qui commence par ssh-ed25519, ecdsa-sha2-… ou \
             ssh-rsa).",
        ));
    }
    let key = raw.trim();
    if key.len() > ssh_key::MAX_LEN {
        return Err(key_too_long());
    }
    if key
        .chars()
        .any(|c| shared::text::invisible(c) || hangul_filler(c))
    {
        return Err(ApiError::new(
            400,
            "invalid_key",
            "Clé publique refusée : caractère invisible dans la clé ou son commentaire.",
        ));
    }
    let fingerprint = ssh_key::fingerprint(key).map_err(|why| {
        ApiError::new(
            400,
            "invalid_key",
            format!(
                "Clé publique refusée : {why}. Attendu : une seule ligne « type base64 \
                 commentaire », sans option, de type ssh-ed25519, ecdsa-sha2-nistp256/384/521 \
                 ou ssh-rsa (3072 bits au moins)."
            ),
        )
    })?;
    Ok((key.to_string(), fingerprint))
}

// --- Lecture ------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct KeyRow {
    id: Uuid,
    name: String,
    public_key: String,
    fingerprint: String,
    created_by: Option<Uuid>,
    created_at: String,
    server_ids: Vec<Uuid>,
}

fn key_select(filter: &str) -> String {
    format!(
        "SELECT k.id, k.name, k.public_key, k.fingerprint, k.created_by, \
                to_char(k.created_at AT TIME ZONE 'UTC', {TS}) AS created_at, \
                COALESCE(array_agg(s.id ORDER BY s.id) FILTER (WHERE s.id IS NOT NULL), \
                         '{{}}') AS server_ids \
         FROM ssh_keys k \
         LEFT JOIN server_ssh_keys sk ON sk.key_id = k.id \
         LEFT JOIN servers s ON s.id = sk.server_id AND s.revoked_at IS NULL \
         {filter} \
         GROUP BY k.id ORDER BY k.created_at, k.id"
    )
}

fn to_key(r: KeyRow) -> SshKey {
    let key_type = r
        .public_key
        .split(' ')
        .next()
        .unwrap_or_default()
        .to_string();
    SshKey {
        id: r.id.to_string(),
        name: r.name,
        key_type,
        public_key: r.public_key,
        fingerprint: r.fingerprint,
        created_by: r.created_by.map(|u| u.to_string()),
        created_at: r.created_at,
        server_ids: r.server_ids.iter().map(Uuid::to_string).collect(),
    }
}

async fn keys(db: &PgPool, id: Option<Uuid>) -> Result<Vec<SshKey>, ApiError> {
    let rows = match id {
        Some(id) => {
            sqlx::query_as::<_, KeyRow>(sqlx::AssertSqlSafe(key_select("WHERE k.id = $1")))
                .bind(id)
                .fetch_all(db)
                .await
        }
        None => {
            sqlx::query_as::<_, KeyRow>(sqlx::AssertSqlSafe(key_select("")))
                .fetch_all(db)
                .await
        }
    }
    .map_err(|e| internal("lecture des cles SSH", e))?;
    Ok(rows.into_iter().map(to_key).collect())
}

/// `GET /api/ssh-keys`
async fn list(
    State(state): State<AppState>,
    _auth: Require<res::Servers, lvl::Read>,
) -> Result<Response, ApiError> {
    Ok(Json(keys(&state.db, None).await?).into_response())
}

// --- Ajout --------------------------------------------------------------------

/// Ligne d'audit dans la transaction `conn` ; `detail` ne contient jamais
/// de secret (une cle publique n'en est pas un, une cle privee n'arrive
/// jamais jusqu'ici).
async fn audit(
    conn: &mut PgConnection,
    actor: Uuid,
    action: &str,
    target: &str,
    detail: serde_json::Value,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(target)
    .bind(detail)
    .execute(conn)
    .await
    .map_err(|e| internal("audit des cles SSH", e))?;
    Ok(())
}

fn duplicate_key() -> ApiError {
    ApiError::new(
        409,
        "duplicate_key",
        "Cette clé est déjà enregistrée (même empreinte).",
    )
}

/// `POST /api/ssh-keys`
async fn create(
    State(state): State<AppState>,
    auth: Require<res::Servers, lvl::Admin>,
    body: Result<Json<NewSshKey>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(input) = body.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            key_too_long()
        } else {
            ApiError::new(422, "validation_failed", "Nom et clé publique requis.")
        }
    })?;
    let (public_key, fingerprint) = checked_key(&input.public_key)?;
    let name = clean_name(&input.name)?;

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| internal("transaction des cles SSH", e))?;
    // Sous verrou : deux ajouts simultanes ne depassent pas le plafond.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('ciphera.ssh_keys'))")
        .execute(&mut *tx)
        .await
        .map_err(|e| internal("verrou des cles SSH", e))?;
    let (count, taken): (i64, bool) =
        sqlx::query_as("SELECT count(*), COALESCE(bool_or(fingerprint = $1), false) FROM ssh_keys")
            .bind(&fingerprint)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| internal("lecture des cles SSH", e))?;
    if taken {
        return Err(duplicate_key());
    }
    if count >= MAX_INSTANCE_KEYS {
        return Err(ApiError::new(
            409,
            "too_many_keys",
            "50 clés SSH au plus par instance : supprimez-en une avant d'en ajouter une autre.",
        ));
    }
    let id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO ssh_keys (id, name, public_key, fingerprint, created_by) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(&name)
    .bind(&public_key)
    .bind(&fingerprint)
    .bind(auth.user.id)
    .execute(&mut *tx)
    .await;
    match inserted {
        Ok(_) => {}
        Err(e)
            if e.as_database_error()
                .is_some_and(|d| d.is_unique_violation()) =>
        {
            return Err(duplicate_key());
        }
        Err(e) => return Err(internal("ajout d'une cle SSH", e)),
    }
    audit(
        &mut tx,
        auth.user.id,
        "ssh_key.create",
        "ssh_key",
        json!({ "key_id": id, "name": name, "fingerprint": fingerprint }),
    )
    .await?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction des cles SSH", e))?;
    let created = keys(&state.db, Some(id))
        .await?
        .pop()
        .ok_or_else(key_not_found)?;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

// --- Suppression ----------------------------------------------------------------

/// `DELETE /api/ssh-keys/{id}`
async fn remove(
    State(state): State<AppState>,
    auth: Require<res::Servers, lvl::Admin>,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    body: Result<Json<DeleteSshKey>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(input) = body.map_err(|_| {
        ApiError::new(
            422,
            "validation_failed",
            "Mot de passe requis pour supprimer une clé.",
        )
    })?;
    let id = Uuid::parse_str(&id).map_err(|_| key_not_found())?;
    // Controle avant le step-up : une demande refusee ne coute aucun essai.
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM ssh_keys WHERE id = $1)")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .map_err(|e| internal("lecture des cles SSH", e))?;
    if !exists {
        return Err(key_not_found());
    }
    let proof = match step_up::verify(
        &state,
        &auth.user,
        ip,
        input.password,
        input.code,
        "ssh_key.delete.failure",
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
        .map_err(|e| internal("transaction des cles SSH", e))?;
    proof.commit(&mut tx).await?;
    // Cle verrouillee : un depot en cours (cles lues `FOR SHARE`) finit
    // d'abord, et son association est vue par la lecture qui suit.
    let found: Option<(String, String)> =
        sqlx::query_as("SELECT name, fingerprint FROM ssh_keys WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| internal("lecture des cles SSH", e))?;
    let Some((name, fingerprint)) = found else {
        return Err(key_not_found());
    };
    // Avant la suppression : la cascade efface les associations.
    let servers: Vec<Uuid> = sqlx::query_scalar(
        "SELECT sk.server_id FROM server_ssh_keys sk \
         JOIN servers s ON s.id = sk.server_id AND s.revoked_at IS NULL \
         WHERE sk.key_id = $1 ORDER BY sk.server_id",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| internal("serveurs d'une cle SSH", e))?;
    // Marqueur persistant (revue T14 I2) : heure de l'horloge, prise apres
    // le verrou de la cle, donc posterieure a la creation de tout depot qui
    // la contenait encore ; seul un depot demande ensuite l'efface.
    sqlx::query("UPDATE servers SET ssh_keys_resync_at = clock_timestamp() WHERE id = ANY($1)")
        .bind(&servers)
        .execute(&mut *tx)
        .await
        .map_err(|e| internal("serveurs a resynchroniser", e))?;
    sqlx::query("DELETE FROM ssh_keys WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| internal("suppression d'une cle SSH", e))?;
    audit(
        &mut tx,
        auth.user.id,
        "ssh_key.delete",
        "ssh_key",
        json!({
            "key_id": id,
            "name": name,
            "fingerprint": fingerprint,
            "resync_server_ids": servers,
            "ip": ip.to_string(),
        }),
    )
    .await?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction des cles SSH", e))?;
    Ok(Json(DeletedSshKey {
        resync_server_ids: servers.iter().map(Uuid::to_string).collect(),
    })
    .into_response())
}

// --- Depot sur un serveur -----------------------------------------------------

fn unknown_key() -> ApiError {
    ApiError::new(
        422,
        "unknown_key",
        "Une des clés demandées n'existe pas (supprimée entre-temps ?) : rechargez la liste.",
    )
}

/// Identifiants demandes, dans l'ordre, sans doublon.
fn requested_ids(raw: &[String]) -> Result<Vec<Uuid>, ApiError> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for text in raw {
        let id = Uuid::parse_str(text).map_err(|_| unknown_key())?;
        if seen.insert(id) {
            ids.push(id);
        }
        // Borne avant toute lecture en base, meme pour une liste geante.
        if ids.len() > MAX_SERVER_KEYS {
            return Err(ApiError::new(
                422,
                "too_many_keys",
                "20 clés SSH au plus par serveur.",
            ));
        }
    }
    Ok(ids)
}

/// `PUT /api/servers/{id}/ssh-keys`
async fn assign(
    State(state): State<AppState>,
    auth: Admin,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    body: Result<Json<AssignSshKeys>, JsonRejection>,
) -> Result<Response, ApiError> {
    let server = ServerId(Uuid::parse_str(&id).map_err(|_| server_not_found())?);
    // Proprietaire seulement ; la tentative d'un administrateur est auditee.
    if auth.role != Role::Owner {
        ops::audit(
            &state.db,
            auth.user.id,
            "server.ssh_keys.forbidden",
            json!({ "server_id": server, "ip": ip.to_string() }),
        )
        .await
        .map_err(|e| internal("audit d'un depot de cles refuse", e))?;
        return Err(forbidden());
    }
    let actor = auth.user.id;
    let Json(input) = body.map_err(|_| {
        ApiError::new(
            422,
            "validation_failed",
            "Liste des clés et mot de passe requis.",
        )
    })?;
    let ids = requested_ids(&input.key_ids)?;
    // Controles avant le step-up : une demande refusee ne coute aucun essai.
    ops::check(&state, server, OpKind::SshKeys, None)
        .await
        .map_err(op_error)?;
    let proof = match step_up::verify(
        &state,
        &auth.user,
        ip,
        input.password,
        input.code,
        "server.ssh_keys.failure",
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
        .map_err(|e| internal("transaction du depot de cles", e))?;
    proof.commit(&mut tx).await?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction du depot de cles", e))?;
    ops::check(&state, server, OpKind::SshKeys, None)
        .await
        .map_err(op_error)?;

    // Association et action ensemble ; rien n'est enregistre si une autre
    // action est en cours ou si une cle a disparu.
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| internal("transaction du depot de cles", e))?;
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, public_key, fingerprint FROM ssh_keys WHERE id = ANY($1) \
         ORDER BY created_at, id FOR SHARE",
    )
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| internal("lecture des cles SSH", e))?;
    if rows.len() != ids.len() {
        return Err(unknown_key());
    }
    let op_id = ops::record_sent(&mut tx, server, actor, OpKind::SshKeys, None)
        .await
        .map_err(op_error)?;
    let previous: Vec<Uuid> =
        sqlx::query_scalar("SELECT key_id FROM server_ssh_keys WHERE server_id = $1")
            .bind(server)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| internal("cles deposees", e))?;
    sqlx::query("DELETE FROM server_ssh_keys WHERE server_id = $1")
        .bind(server)
        .execute(&mut *tx)
        .await
        .map_err(|e| internal("depot des cles", e))?;
    sqlx::query("INSERT INTO server_ssh_keys (server_id, key_id) SELECT $1, unnest($2::uuid[])")
        .bind(server)
        .bind(&ids)
        .execute(&mut *tx)
        .await
        .map_err(|e| internal("depot des cles", e))?;
    audit(
        &mut tx,
        actor,
        "server.ssh_keys.assign",
        "server",
        json!({
            "server_id": server,
            "op_id": op_id,
            "key_ids": rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            "fingerprints": rows.iter().map(|r| r.2.as_str()).collect::<Vec<_>>(),
            "ip": ip.to_string(),
        }),
    )
    .await?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction du depot de cles", e))?;

    let op = proto::ServerOp::SetSshKeys {
        keys: rows.into_iter().map(|r| r.1).collect(),
    };
    if let Err(e) = ops::dispatch(&state, server, op_id, &op) {
        restore(&state.db, server, op_id, &previous, &e).await;
        return Err(op_error(e));
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(CreatedServerOp {
            op_id: op_id.to_string(),
        }),
    )
        .into_response())
}

/// Ordre non transmis : l'action `op_id` passe `failed` et l'association
/// precedente (cles encore existantes) est remise, dans une transaction et
/// seulement si l'action etait encore `sent`. Transaction impossible :
/// l'action est conclue seule (`ops::finish_retrying`) et l'association
/// demandee reste, avec son action `failed`.
async fn restore(db: &PgPool, server: ServerId, op_id: Uuid, previous: &[Uuid], e: &OpError) {
    let detail = ops::unsent_detail(e);
    let restored = async {
        let mut tx = db.begin().await?;
        let failed = sqlx::query(
            "UPDATE server_ops SET status = 'failed', detail = $2, finished_at = now() \
             WHERE id = $1 AND status = 'sent'",
        )
        .bind(op_id)
        .bind(ops::detail_text(&detail))
        .execute(&mut *tx)
        .await?;
        if failed.rows_affected() == 1 {
            sqlx::query("DELETE FROM server_ssh_keys WHERE server_id = $1")
                .bind(server)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO server_ssh_keys (server_id, key_id) \
                 SELECT $1, id FROM ssh_keys WHERE id = ANY($2)",
            )
            .bind(server)
            .bind(previous)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }
    .await;
    if let Err(err) = restored {
        tracing::error!(server_id = %server, %op_id, "association des cles non remise : {err}");
        ops::finish_retrying(db, op_id, "failed", &detail).await;
    }
}
