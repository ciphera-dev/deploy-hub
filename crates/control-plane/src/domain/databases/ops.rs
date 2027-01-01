//! Envoi de l'etat voulu des bases aux agents, accuses, rotation en deux
//! temps et cycle de vie (v0.2, tranche 3, tache 9).
//!
//! - L'etat voulu complet d'une base (`EnsureDatabase`) part apres chaque
//!   changement ([`push`]) et repart a chaque `State` de l'agent
//!   ([`send_all`]), comme les retraits d'environnement : un serveur hors
//!   ligne le recoit a sa reconnexion.
//! - Chaque ordre est verifie par `ControlToAgent::validate` avant l'envoi :
//!   un ordre hors limites ne part pas, la base (ou l'operation) passe en
//!   echec avec un message fixe.
//! - Un rapport (`DatabaseStatus`, `DatabaseOpResult`, `DatabaseRemoved`)
//!   n'est pris que du serveur de la base ; venu d'un autre, il est ignore.
//! - Rotation (D7) : le nouveau mot de passe est scelle sur la ligne
//!   `database_ops`, envoye et renvoye avec le meme `op_id` tant qu'il n'est
//!   pas accuse ; il n'est adopte qu'a l'accuse `ok: true`.
//! - Operation sans accuse (tache 18, suivi Q07 I3) : renvoyee a chaque
//!   `State`, et par le balayage periodique ([`sweep_ops`]) apres un delai
//!   croissant ([`OP_RETRY_DELAYS_SECS`]) ; close en echec
//!   ([`OP_EXPIRED`]) [`OP_GIVE_UP_SECS`] apres sa demande, avec l'audit de
//!   son resultat. « Relancer » ([`retry_op`]) la renvoie tout de suite.
//!
//! Aucun mot de passe n'est journalise : les journaux ne portent que des
//! identifiants et des textes fixes (jamais le texte de sqlx ni un ordre).

use proto::{
    ControlToAgent, DatabaseLink, DatabaseOpKind, DatabaseSpec, DatabaseState, DatabaseStatus,
    EnvValue, ImageRef, database_messages,
};
use serde_json::json;
use shared::databases::{Account, MAX_REPLICAS, image_for};
use shared::ids::{DatabaseId, EnvironmentId, ProjectId, ServerId};
use sqlx::PgConnection;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    Database, DbError, DbState, Link, MIN_AGENT_PROTO, OpKind, Secrets, link, readiness, store,
};
use crate::agents::registry::SendError;
use crate::domain::deployments::{self, orchestrator};
use crate::domain::variables;
use crate::secrets::{SecretBox, labels};
use crate::state::AppState;

/// Etat d'une base dont l'agent parle un protocole < 8 (D12).
pub const AGENT_OUTDATED: &str = "Agent trop ancien : mettez à jour ce serveur.";
/// Etat d'une base dont l'etat voulu sort des limites du protocole : il
/// n'est pas envoye.
pub const INVALID_SPEC: &str =
    "État voulu de la base refusé avant l'envoi (hors des limites du protocole).";
/// Issue d'une operation dont l'ordre sort des limites du protocole.
const INVALID_OP: &str = "Opération refusée avant l'envoi (hors des limites du protocole).";
/// Issue d'un `ok: false` sans message de l'agent.
const OP_FAILED: &str = "L'agent n'a pas pu appliquer l'opération.";
/// Issue d'une rotation dont le nouveau mot de passe est illisible (accusee,
/// ou a renvoyer).
const OP_UNREADABLE: &str = "Nouveau mot de passe illisible : rotation abandonnée.";
/// Issue d'un redemarrage sans accuse de l'agent [`OP_GIVE_UP_SECS`] apres
/// sa demande.
pub const OP_EXPIRED: &str = "Aucune réponse de l'agent en 24 heures : opération abandonnée.";
/// Issue d'une rotation sans accuse [`OP_GIVE_UP_SECS`] apres sa demande :
/// l'agent a pu l'appliquer sans que l'accuse arrive (revue Q18a, M2).
pub const OP_EXPIRED_ROTATION: &str = "Aucune réponse de l'agent en 24 heures. \
L'agent a peut-être appliqué le nouveau mot de passe : lancez une nouvelle rotation.";

/// Texte d'echec d'une operation de genre `kind` close sans accuse.
fn expired_message(kind: &str) -> &'static str {
    match OpKind::parse(kind) {
        Some(OpKind::Restart) => OP_EXPIRED,
        _ => OP_EXPIRED_ROTATION,
    }
}

/// Delais (secondes) entre un envoi d'une operation sans accuse et son
/// renvoi : 1, 2, 5, 10 puis 30 min ; le dernier se repete.
pub const OP_RETRY_DELAYS_SECS: [i64; 5] = [60, 120, 300, 600, 1800];
/// Une operation sans accuse est close en echec 24 h apres sa demande.
pub const OP_GIVE_UP_SECS: i64 = 24 * 3600;
/// « Relancer » est refuse moins de 30 s apres le dernier envoi.
pub const OP_RETRY_MIN_SECS: i64 = 30;

/// Delai avant le renvoi qui suit le `sent`-ieme envoi (1 pour le premier).
pub fn retry_delay_secs(sent: i32) -> i64 {
    let index = usize::try_from(sent.saturating_sub(1)).unwrap_or(0);
    OP_RETRY_DELAYS_SECS[index.min(OP_RETRY_DELAYS_SECS.len() - 1)]
}

// --- Etat voulu -------------------------------------------------------------

fn env_value(mut secret: Zeroizing<String>) -> EnvValue {
    // Deplace le clair sans copie ; la chaine videe est effacee.
    EnvValue::new(std::mem::take(&mut *secret))
}

fn build_spec(db: &Database, secrets: Secrets) -> DatabaseSpec {
    let Secrets {
        app,
        admin,
        replication,
    } = secrets;
    DatabaseSpec {
        database_id: DatabaseId(db.id),
        engine: db.engine,
        image: ImageRef(db.image.clone()),
        name: db.name.clone(),
        link: db.link.as_ref().map(|l| DatabaseLink {
            project_id: ProjectId(l.project_id),
            environment_id: EnvironmentId(l.environment_id),
        }),
        replicas: db.replicas.iter().map(|r| r.index).collect(),
        app_password: env_value(app),
        admin_password: env_value(admin),
        replication_password: replication.map(env_value),
    }
}

/// Etat voulu complet de la base `id` : mots de passe descelles ici
/// seulement, portes par des `EnvValue` (effaces a leur liberation, masques
/// par `Debug`).
pub async fn spec(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    id: Uuid,
) -> Result<DatabaseSpec, DbError> {
    let db = store::get(conn, id).await?.ok_or(DbError::NotFound)?;
    let opened = store::open_secrets(conn, secrets, id).await?;
    Ok(build_spec(&db, opened))
}

/// Echec pose par le plan de controle ([`INVALID_SPEC`]) : une base qui se
/// creait fait echouer les deploiements qui l'attendent (tache 13).
async fn set_failed(state: &AppState, id: Uuid, message: &str) -> sqlx::Result<()> {
    let mut tx = state.db.begin().await?;
    let previous: Option<String> =
        sqlx::query_scalar("SELECT state FROM databases WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    sqlx::query("UPDATE databases SET state = 'failed', state_message = $2 WHERE id = $1")
        .bind(id)
        .bind(message)
        .execute(&mut *tx)
        .await?;
    if previous.as_deref() == Some("creating") {
        readiness::settled(&mut tx, state, id, Some(message)).await?;
    }
    tx.commit().await
}

/// Agent de `server` en protocole < 8 : ses bases `creating` ou `running`
/// passent en echec (D12). L'etat voulu est garde, renvoye a l'agent mis a
/// jour. Les deploiements qui attendaient une base `creating` echouent tout
/// de suite avec la raison (revue Q13, M5). Lignes verrouillees par
/// identifiant (ordre fixe), puis environnements : meme ordre que
/// [`on_status`].
async fn fail_outdated(state: &AppState, server: Uuid) -> sqlx::Result<()> {
    let mut tx = state.db.begin().await?;
    let failed: Vec<(Uuid, String)> = sqlx::query_as(
        "WITH old AS (SELECT id, state FROM databases \
                      WHERE server_id = $1 AND state IN ('creating', 'running') \
                      ORDER BY id FOR UPDATE) \
         UPDATE databases d SET state = 'failed', state_message = $2 FROM old \
         WHERE d.id = old.id RETURNING d.id, old.state",
    )
    .bind(server)
    .bind(AGENT_OUTDATED)
    .fetch_all(&mut *tx)
    .await?;
    if !failed.is_empty() {
        tracing::warn!(%server, failed = failed.len(), "agent trop ancien pour les bases : bases en echec");
    }
    for (id, previous) in &failed {
        if previous == "creating" {
            readiness::settled(&mut tx, state, *id, Some(AGENT_OUTDATED)).await?;
        }
    }
    tx.commit().await
}

/// Issue d'un envoi verifie ([`send_ensure`]), appliquee apres le verrou.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    /// Parti, ou renvoye au prochain `State` (agent absent, file pleine).
    Done,
    /// Hors des limites du protocole : non envoye.
    Invalid,
    /// Agent < 8 : non envoye.
    Outdated,
}

/// Envoie `order` (un `EnsureDatabase` de la base `id`) a `server`, apres
/// l'avoir verifie. Un envoi est un `try_send` local (jamais d'attente
/// reseau) : il se fait sous le verrou partage de la ligne.
fn send_ensure(state: &AppState, server: Uuid, id: Uuid, order: ControlToAgent) -> Sent {
    if order.validate().is_err() {
        tracing::error!(database = %id, %server, "etat voulu de la base hors limites : non envoye");
        return Sent::Invalid;
    }
    match state.agents.send(ServerId(server), order) {
        Ok(()) => Sent::Done,
        Err(SendError::Unsupported) => Sent::Outdated,
        Err(e) => {
            tracing::warn!(database = %id, %server, "etat voulu de la base non envoye : {e}");
            Sent::Done
        }
    }
}

/// Suite d'un [`send_ensure`], hors du verrou partage (aucune montee de
/// verrou, donc aucune attente croisee entre deux envois).
async fn after_ensure(state: &AppState, server: Uuid, id: Uuid, sent: Sent) -> sqlx::Result<()> {
    match sent {
        Sent::Done => Ok(()),
        Sent::Invalid => set_failed(state, id, INVALID_SPEC).await,
        Sent::Outdated => fail_outdated(state, server).await,
    }
}

/// Serveur de la base `id`, ligne verrouillee en partage (`FOR SHARE`) :
/// la suppression ([`delete`]) prend le verrou exclusif, donc un etat voulu
/// lu avant elle part avant son `RemoveDatabase`, et un etat voulu lu apres
/// elle ne trouve plus la base (revue Q09, I1).
async fn lock_shared(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar("SELECT server_id FROM databases WHERE id = $1 FOR SHARE")
        .bind(id)
        .fetch_optional(conn)
        .await
}

/// Etat voulu de la base `id`, lu et envoye sous le verrou partage de sa
/// ligne (`server` : serveur attendu, `None` pour celui de la base). Base
/// absente (ou placee ailleurs) : [`DbError::NotFound`].
async fn push_locked(state: &AppState, id: Uuid, server: Option<Uuid>) -> Result<(), DbError> {
    let mut tx = state.db.begin().await?;
    let placed = lock_shared(&mut tx, id).await?;
    let server = match (placed, server) {
        (Some(placed), None) => placed,
        (Some(placed), Some(wanted)) if placed == wanted => placed,
        _ => return Err(DbError::NotFound),
    };
    let order = ControlToAgent::EnsureDatabase(spec(&mut tx, &state.secrets, id).await?);
    let sent = send_ensure(state, server, id, order);
    tx.commit().await?;
    after_ensure(state, server, id, sent).await?;
    Ok(())
}

/// Envoie l'etat voulu de la base `id` a l'agent de son serveur, s'il est
/// connecte (sinon, il part a la reconnexion). Agent < 8 : la base passe en
/// echec ([`AGENT_OUTDATED`]).
pub async fn push(state: &AppState, id: Uuid) -> Result<(), DbError> {
    push_locked(state, id, None).await
}

/// Apres le commit d'une suppression d'environnement ou de projet : l'etat
/// voulu, desormais sans lien, part a chaque base qui y etait liee, pour que
/// l'agent detache tout de suite les conteneurs de son reseau (C1, D9). Au
/// mieux : une erreur est journalisee, l'etat repart au prochain `State`.
pub async fn push_unlinked(state: &AppState, ids: &[Uuid]) {
    for id in ids {
        if let Err(e) = push(state, *id).await {
            tracing::warn!(database = %id, "etat voulu sans lien non envoye ({e}) : renvoye au prochain etat de l'agent");
        }
    }
}

// --- Renvoi a chaque `State` ------------------------------------------------

/// Ligne `database_ops` en attente.
#[derive(sqlx::FromRow)]
struct PendingRow {
    id: Uuid,
    database_id: Uuid,
    kind: String,
    password_sealed: Option<Vec<u8>>,
}

fn op_order(secrets: &SecretBox, row: PendingRow) -> Result<(Uuid, Uuid, ControlToAgent), DbError> {
    let op = match (OpKind::parse(&row.kind), row.password_sealed) {
        (Some(OpKind::Rotate), Some(sealed)) => DatabaseOpKind::RotatePassword {
            password: env_value(store::open(
                secrets,
                &labels::database_op_password(row.id),
                &sealed,
            )?),
        },
        (Some(OpKind::Restart), _) => DatabaseOpKind::Restart,
        _ => return Err(DbError::Seal),
    };
    Ok((
        row.id,
        row.database_id,
        ControlToAgent::DatabaseOp {
            op_id: row.id,
            database_id: DatabaseId(row.database_id),
            op,
        },
    ))
}

/// Verrouille l'operation `op` si elle est toujours ouverte (`FOR
/// UPDATE`) : faux si elle est close (ou inconnue). Une operation lue sans
/// verrou (liste du balayage, de `send_all`) peut avoir ete accusee, et
/// une plus recente lancee, entre-temps : elle ne doit plus partir (revue
/// Q18a, I1).
async fn lock_open_op(conn: &mut PgConnection, op: Uuid) -> sqlx::Result<bool> {
    let open: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM database_ops WHERE id = $1 AND finished_at IS NULL FOR UPDATE",
    )
    .bind(op)
    .fetch_optional(conn)
    .await?;
    Ok(open.is_some())
}

/// Issue d'un [`send_op`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpSent {
    /// Parti (et compte).
    Sent,
    /// Close entre la lecture et l'envoi : rien envoye.
    Closed,
    /// Hors des limites du protocole : close en echec, rien envoye.
    Invalid,
    /// Agent < 8 : rien envoye, bases du serveur en echec.
    Outdated,
    /// Agent absent ou file pleine : repart plus tard.
    NotSent,
}

/// Envoie l'operation `op` de la base `id` a `server`, apres l'avoir
/// verifiee (hors limites : close en echec avec l'audit de son resultat,
/// jamais envoyee). L'envoi (un `try_send` local, sans attente reseau) se
/// fait dans une transaction courte, sous le verrou de la ligne de
/// l'operation, et seulement si elle est encore ouverte ; l'envoi parti y
/// est compte ([`record_sent`]). Un accuse (qui met a jour la meme ligne)
/// attend donc la fin de l'envoi : une operation close n'est jamais
/// renvoyee apres une plus recente.
async fn send_op(
    state: &AppState,
    conn: &mut PgConnection,
    server: Uuid,
    (op, id, order): (Uuid, Uuid, ControlToAgent),
) -> sqlx::Result<OpSent> {
    if order.validate().is_err() {
        tracing::error!(database = %id, op = %op, %server, "operation de base hors limites : non envoyee");
        close_failed(conn, op, id, INVALID_OP, "invalid_op").await?;
        return Ok(OpSent::Invalid);
    }
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    if !lock_open_op(&mut tx, op).await? {
        tracing::debug!(database = %id, op = %op, "operation de base close entre-temps : non renvoyee");
        tx.rollback().await?;
        return Ok(OpSent::Closed);
    }
    let sent = match state.agents.send(ServerId(server), order) {
        Ok(()) => {
            record_sent(&mut tx, op, orchestrator::now(state)).await?;
            OpSent::Sent
        }
        Err(SendError::Unsupported) => OpSent::Outdated,
        Err(e) => {
            tracing::warn!(database = %id, op = %op, %server, "operation de base non envoyee : {e}");
            OpSent::NotSent
        }
    };
    tx.commit().await?;
    if sent == OpSent::Outdated {
        fail_outdated(state, server).await?;
    }
    Ok(sent)
}

/// Envoi de l'operation `op` parti a `now` (secondes Unix de l'horloge de
/// l'application) : un envoi de plus, renvoi du apres
/// [`retry_delay_secs`] de ce nombre d'envois.
async fn record_sent(conn: &mut PgConnection, op: Uuid, now: f64) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE database_ops SET attempts = attempts + 1, last_sent_at = to_timestamp($2), \
             next_attempt_at = to_timestamp($2) \
                 + make_interval(secs => ($3::int8[])[LEAST(attempts + 1, $4)]) \
         WHERE id = $1 AND finished_at IS NULL",
    )
    .bind(op)
    .bind(now)
    .bind(OP_RETRY_DELAYS_SECS.as_slice())
    .bind(i32::try_from(OP_RETRY_DELAYS_SECS.len()).unwrap_or(i32::MAX))
    .execute(conn)
    .await?;
    Ok(())
}

/// Audit du resultat d'une operation de genre `kind`.
fn result_action(kind: &str) -> &'static str {
    match OpKind::parse(kind) {
        Some(OpKind::Restart) => "database.restart.result",
        _ => "database.rotate.result",
    }
}

/// Close en echec l'operation `op` de la base `id`, sans accuse de l'agent
/// (hors limites, illisible, sans reponse), avec l'audit de son resultat
/// (`ok: false`, `reason`, jamais de valeur) dans la meme transaction.
/// Deja close : rien.
async fn close_failed(
    conn: &mut PgConnection,
    op: Uuid,
    id: Uuid,
    message: &str,
    reason: &'static str,
) -> sqlx::Result<()> {
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    let closed: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "UPDATE database_ops SET finished_at = now(), outcome = 'failed', message = $2 \
         WHERE id = $1 AND finished_at IS NULL RETURNING kind, requested_by",
    )
    .bind(op)
    .bind(message)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((kind, requested_by)) = closed {
        audit(
            &mut tx,
            None,
            result_action(&kind),
            json!({
                "database_id": id,
                "op_id": op,
                "ok": false,
                "reason": reason,
                "requested_by": requested_by,
            }),
        )
        .await?;
    }
    tx.commit().await
}

/// A chaque `State` de l'agent `server` (reconnexion comprise) : l'etat
/// voulu de chacune de ses bases, PUIS ses operations en attente, puis les
/// retraits pas encore accuses. L'etat voulu d'une base part avant son
/// operation : rejoue apres une rotation, il remettrait l'ancien mot de
/// passe (revue Q09, I2). Agent < 8 : ses bases passent en echec et rien
/// n'est envoye (D12).
pub async fn send_all(state: &AppState, server: Uuid) -> sqlx::Result<()> {
    let Some(version) = state.agents.version(ServerId(server)) else {
        return Ok(());
    };
    if i32::from(version) < MIN_AGENT_PROTO {
        return fail_outdated(state, server).await;
    }
    let mut conn = state.db.acquire().await?;

    // 1. Etat voulu de chaque base du serveur, chacune sous le verrou
    // partage de sa ligne (ordonne avec sa suppression).
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM databases WHERE server_id = $1 ORDER BY created_at, id")
            .bind(server)
            .fetch_all(&mut *conn)
            .await?;
    for id in ids {
        match push_locked(state, id, Some(server)).await {
            Ok(()) => {}
            // Supprimee entre-temps.
            Err(DbError::NotFound) => {}
            Err(DbError::Db(e)) => return Err(e),
            Err(e) => tracing::error!(database = %id, "etat voulu de la base non envoye ({e})"),
        }
    }

    // 2. Operations en attente, avec leur `op_id` (point de revue 2). Une
    // operation illisible (mot de passe qui ne s'ouvre plus) est close en
    // echec : renvoyee, elle echouerait toujours (revue Q09, M1).
    let pending: Vec<PendingRow> = sqlx::query_as(
        "SELECT o.id, o.database_id, o.kind, o.password_sealed FROM database_ops o \
         JOIN databases d ON d.id = o.database_id \
         WHERE d.server_id = $1 AND o.finished_at IS NULL ORDER BY o.requested_at, o.id",
    )
    .bind(server)
    .fetch_all(&mut *conn)
    .await?;
    for row in pending {
        let (op, id) = (row.id, row.database_id);
        match op_order(&state.secrets, row) {
            Ok(order) => {
                send_op(state, &mut conn, server, order).await?;
            }
            Err(e) => {
                tracing::error!(database = %id, op = %op, "operation de base illisible ({e}) : close en echec");
                close_failed(&mut conn, op, id, OP_UNREADABLE, "unreadable").await?;
            }
        }
    }

    // 3. Retraits pas encore accuses.
    send_removals(state, &mut conn, server).await
}

async fn send_removals(
    state: &AppState,
    conn: &mut PgConnection,
    server: Uuid,
) -> sqlx::Result<()> {
    let removals: Vec<Uuid> = sqlx::query_scalar(
        "SELECT database_id FROM database_removals WHERE server_id = $1 \
         ORDER BY requested_at, database_id",
    )
    .bind(server)
    .fetch_all(&mut *conn)
    .await?;
    for id in removals {
        let order = ControlToAgent::RemoveDatabase {
            database_id: DatabaseId(id),
        };
        match state.agents.send(ServerId(server), order) {
            Ok(()) => {}
            Err(SendError::Unsupported) => return fail_outdated(state, server).await,
            Err(e) => {
                tracing::warn!(database = %id, %server, "retrait de base non envoye : {e}");
            }
        }
    }
    Ok(())
}

// --- Renvois a delai croissant et borne de 24 h ----------------------------

/// Bilan d'un balayage des operations en attente.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Operations closes en echec ([`OP_EXPIRED`]).
    pub expired: usize,
    /// Operations renvoyees a leur agent.
    pub resent: usize,
}

/// Operation en attente dont le renvoi est du, avec le serveur de sa base,
/// lue sans verrou par [`due_ops`] : [`resend_due`] la reverifie sous
/// verrou avant de l'envoyer.
#[derive(sqlx::FromRow)]
pub struct DueOp {
    id: Uuid,
    database_id: Uuid,
    kind: String,
    password_sealed: Option<Vec<u8>>,
    server_id: Uuid,
}

impl DueOp {
    /// Identifiant de l'operation.
    pub fn op_id(&self) -> Uuid {
        self.id
    }
}

/// Close en echec ([`OP_EXPIRED`], [`OP_EXPIRED_ROTATION`]) toute operation
/// sans accuse [`OP_GIVE_UP_SECS`] apres sa demande, avec l'audit de son
/// resultat ; rend leur nombre.
async fn expire_ops(conn: &mut PgConnection, now: f64) -> sqlx::Result<usize> {
    #[allow(clippy::cast_precision_loss)]
    let give_up = OP_GIVE_UP_SECS as f64;
    let expired: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT id, database_id, kind FROM database_ops \
         WHERE finished_at IS NULL AND requested_at <= to_timestamp($1::float8 - $2::float8) \
         ORDER BY requested_at, id",
    )
    .bind(now)
    .bind(give_up)
    .fetch_all(&mut *conn)
    .await?;
    for (op, id, kind) in &expired {
        tracing::warn!(database = %id, op = %op, "operation de base sans accuse en 24 h : close en echec");
        close_failed(conn, *op, *id, expired_message(kind), "no_ack").await?;
    }
    Ok(expired.len())
}

/// Operations en attente dont le renvoi est du a `now` (jamais parties, ou
/// [`retry_delay_secs`] apres leur dernier envoi), sans verrou.
pub async fn due_ops(state: &AppState) -> sqlx::Result<Vec<DueOp>> {
    let now = orchestrator::now(state);
    sqlx::query_as(
        "SELECT o.id, o.database_id, o.kind, o.password_sealed, d.server_id \
         FROM database_ops o JOIN databases d ON d.id = o.database_id \
         WHERE o.finished_at IS NULL \
           AND (o.next_attempt_at IS NULL OR o.next_attempt_at <= to_timestamp($1::float8)) \
         ORDER BY o.requested_at, o.id",
    )
    .bind(now)
    .fetch_all(&state.db)
    .await
}

/// Renvoie l'operation `due` (lue par [`due_ops`]) a l'agent de sa base
/// s'il est connecte en protocole >= 8, et seulement si elle est encore
/// ouverte ([`send_op`]) ; vrai si elle est partie. Illisible : close en
/// echec.
pub async fn resend_due(state: &AppState, due: DueOp) -> sqlx::Result<bool> {
    let server = due.server_id;
    let connected = state
        .agents
        .version(ServerId(server))
        .is_some_and(|v| i32::from(v) >= MIN_AGENT_PROTO);
    if !connected {
        // Hors ligne (ou agent trop ancien, traite par `send_all`) :
        // l'operation repart a la reconnexion.
        return Ok(false);
    }
    let (op, id) = (due.id, due.database_id);
    let pending = PendingRow {
        id: due.id,
        database_id: due.database_id,
        kind: due.kind,
        password_sealed: due.password_sealed,
    };
    let mut conn = state.db.acquire().await?;
    match op_order(&state.secrets, pending) {
        Ok(order) => {
            let sent = send_op(state, &mut conn, server, order).await?;
            if sent == OpSent::Sent {
                tracing::info!(database = %id, op = %op, "operation de base sans accuse : renvoyee");
            }
            Ok(sent == OpSent::Sent)
        }
        Err(e) => {
            tracing::error!(database = %id, op = %op, "operation de base illisible ({e}) : close en echec");
            close_failed(&mut conn, op, id, OP_UNREADABLE, "unreadable").await?;
            Ok(false)
        }
    }
}

/// Balayage periodique (chien de garde des deploiements, chaque minute) :
/// 1. toute operation sans accuse [`OP_GIVE_UP_SECS`] apres sa demande est
///    close en echec ([`OP_EXPIRED`]), avec l'audit de son resultat
///    (`ok: false`) : D15 ne reste pas bloque jusqu'a une reconnexion ;
/// 2. toute operation dont le renvoi est du (jamais partie, ou
///    [`retry_delay_secs`] apres son dernier envoi) repart, avec le meme
///    `op_id`, a l'agent de sa base s'il est connecte en protocole >= 8.
///
/// Rejouer une operation est sans danger : l'agent la reconnait par son
/// `op_id` (tache 7).
pub async fn sweep_ops(state: &AppState) -> sqlx::Result<SweepReport> {
    let now = orchestrator::now(state);
    let mut conn = state.db.acquire().await?;
    let expired = expire_ops(&mut conn, now).await?;
    drop(conn);
    let mut resent = 0;
    for due in due_ops(state).await? {
        if resend_due(state, due).await? {
            resent += 1;
        }
    }
    Ok(SweepReport { expired, resent })
}

/// « Relancer » (`POST /api/databases/{id}/ops/retry`) : renvoie tout de
/// suite l'operation en attente de la base `id`, avec le meme `op_id`, et
/// rend son identifiant. Tout se fait dans une transaction, sous le verrou
/// de la base puis de l'operation : borne de [`OP_RETRY_MIN_SECS`] posee
/// par un `UPDATE` conditionnel (deux relances simultanees : une seule
/// passe), envoi local, comptage, audit `database.op.retry` (jamais de
/// valeur), commit. Refus, sans rien envoyer ni auditer :
/// - aucune operation en attente : [`DbError::NoPendingOp`] ;
/// - agent hors ligne, ou file d'envoi pleine : [`DbError::AgentOffline`]
///   (l'operation repart au balayage ou a la reconnexion) ;
/// - agent en protocole < 8 : [`DbError::AgentOutdated`] ;
/// - dernier envoi il y a moins de [`OP_RETRY_MIN_SECS`] :
///   [`DbError::RetryTooSoon`] ;
/// - ordre hors limites ou mot de passe illisible : l'operation est close en
///   echec (audit de son resultat), [`DbError::OpAbandoned`].
pub async fn retry_op(state: &AppState, id: Uuid, actor: Uuid) -> Result<Uuid, DbError> {
    let now = orchestrator::now(state);
    let mut tx = state.db.begin().await?;
    let db = store::lock(&mut tx, id).await?.ok_or(DbError::NotFound)?;
    let row: Option<PendingRow> = sqlx::query_as(
        "SELECT id, database_id, kind, password_sealed FROM database_ops \
         WHERE database_id = $1 AND finished_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let row = row.ok_or(DbError::NoPendingOp)?;
    match state.agents.version(ServerId(db.server_id)) {
        None => return Err(DbError::AgentOffline),
        Some(v) if i32::from(v) < MIN_AGENT_PROTO => return Err(DbError::AgentOutdated),
        Some(_) => {}
    }
    #[allow(clippy::cast_precision_loss)]
    let min_gap = OP_RETRY_MIN_SECS as f64;
    let claimed: Option<i32> = sqlx::query_scalar(
        "UPDATE database_ops SET last_sent_at = to_timestamp($2::float8) \
         WHERE id = $1 AND finished_at IS NULL \
           AND (last_sent_at IS NULL OR last_sent_at <= to_timestamp($2::float8 - $3::float8)) \
         RETURNING attempts",
    )
    .bind(row.id)
    .bind(now)
    .bind(min_gap)
    .fetch_optional(&mut *tx)
    .await?;
    let attempts = claimed.ok_or(DbError::RetryTooSoon)?;
    let (op, kind) = (row.id, row.kind.clone());
    let order = match op_order(&state.secrets, row) {
        Ok((_, _, order)) if order.validate().is_ok() => order,
        other => {
            let (message, reason) = match other {
                Ok(_) => (INVALID_OP, "invalid_op"),
                Err(_) => (OP_UNREADABLE, "unreadable"),
            };
            tracing::error!(database = %id, op = %op, "operation de base impossible a renvoyer ({reason}) : close en echec");
            close_failed(&mut tx, op, id, message, reason).await?;
            tx.commit().await?;
            return Err(DbError::OpAbandoned);
        }
    };
    match state.agents.send(ServerId(db.server_id), order) {
        Ok(()) => {}
        Err(SendError::Unsupported) => {
            tx.rollback().await?;
            fail_outdated(state, db.server_id).await?;
            return Err(DbError::AgentOutdated);
        }
        Err(e) => {
            tracing::warn!(database = %id, op = %op, "operation de base non relancee : {e}");
            tx.rollback().await?;
            return Err(DbError::AgentOffline);
        }
    }
    record_sent(&mut tx, op, now).await?;
    audit(
        &mut tx,
        Some(actor),
        "database.op.retry",
        json!({
            "database_id": id,
            "name": db.name,
            "engine": db.engine.as_str(),
            "server_id": db.server_id,
            "op_id": op,
            "kind": kind,
            "attempts": attempts,
        }),
    )
    .await?;
    tx.commit().await?;
    Ok(op)
}

// --- Rapports de l'agent ----------------------------------------------------

/// Vrai si la base `id` est placee sur `server` (ligne verrouillee, `FOR
/// UPDATE`) ; faux si elle est inconnue ou si le rapport vient d'un autre
/// serveur (ignore, M12).
async fn owned_by(
    conn: &mut PgConnection,
    id: Uuid,
    server: Uuid,
    what: &'static str,
) -> sqlx::Result<bool> {
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT server_id FROM databases WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(conn)
            .await?;
    match owner {
        Some(s) if s == server => Ok(true),
        Some(_) => {
            tracing::warn!(database = %id, %server, "{what} d'une base d'un autre serveur : ignore");
            Ok(false)
        }
        None => {
            tracing::debug!(database = %id, %server, "{what} d'une base inconnue : ignore");
            Ok(false)
        }
    }
}

/// Etat d'une base (ou d'un replica) en echec dont l'agent a donne un texte
/// hors de la liste fixe du protocole (revue Q18a, M3) : aucun texte libre
/// de l'agent n'est garde ni montre.
pub const UNKNOWN_FAILURE: &str = "Cause inconnue.";

/// Etat rapporte, et message d'echec : une constante de
/// [`database_messages`], sinon [`UNKNOWN_FAILURE`].
fn split_state(state: &DatabaseState) -> (&'static str, Option<&'static str>) {
    match state {
        DatabaseState::Creating => ("creating", None),
        DatabaseState::Running => ("running", None),
        DatabaseState::Failed { message } => (
            "failed",
            Some(database_messages::known(message).unwrap_or(UNKNOWN_FAILURE)),
        ),
    }
}

/// Rapport `DatabaseStatus` de l'agent `server` : etat, mesures (gardees
/// quand elles ne sont pas mesurees), etat des replicas. Un replica dont le
/// rang n'est pas dans l'etat voulu est ignore (revue Q03, M3).
///
/// L'etat rapporte remplace toujours celui de la ligne, meme un echec pose
/// par le plan de controle ([`INVALID_SPEC`], [`AGENT_OUTDATED`]) : l'agent
/// decrit ce qui tourne vraiment (une base creee avant l'echec tourne
/// toujours). L'echec revient au prochain envoi refuse (revue Q09, M5).
pub async fn on_status(state: &AppState, server: Uuid, status: DatabaseStatus) -> sqlx::Result<()> {
    let id = status.database_id.0;
    let mut tx = state.db.begin().await?;
    if !owned_by(&mut tx, id, server, "etat").await? {
        return Ok(());
    }
    let previous: String = sqlx::query_scalar("SELECT state FROM databases WHERE id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let (db_state, message) = split_state(&status.state);
    let used = status
        .used_bytes
        .map(|b| i64::try_from(b).unwrap_or(i64::MAX));
    let connections = status
        .connections
        .map(|c| i32::try_from(c).unwrap_or(i32::MAX));
    // Retour en `creating` (base recreee par l'agent) : la borne d'attente
    // des deploiements repart de maintenant (revue Q13, M1).
    sqlx::query(
        "UPDATE databases SET state = $2, state_message = $3, \
             used_bytes = COALESCE($4, used_bytes), connections = COALESCE($5, connections), \
             measured_at = CASE WHEN $4::int8 IS NULL AND $5::int4 IS NULL THEN measured_at \
                                ELSE now() END, \
             creating_since = CASE WHEN $2 = 'creating' AND state <> 'creating' \
                                   THEN to_timestamp($6::float8) ELSE creating_since END \
         WHERE id = $1",
    )
    .bind(id)
    .bind(db_state)
    .bind(message)
    .bind(used)
    .bind(connections)
    .bind(orchestrator::now(state))
    .execute(&mut *tx)
    .await?;
    let wanted: Vec<i16> =
        sqlx::query_scalar("SELECT replica_index FROM database_replicas WHERE database_id = $1")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
    for replica in &status.replicas {
        let index = i16::from(replica.index);
        if !wanted.contains(&index) {
            tracing::debug!(database = %id, "replica hors de l'etat voulu : ignore");
            continue;
        }
        let (replica_state, message) = split_state(&replica.state);
        sqlx::query(
            "UPDATE database_replicas SET state = $3, state_message = $4 \
             WHERE database_id = $1 AND replica_index = $2",
        )
        .bind(id)
        .bind(index)
        .bind(replica_state)
        .bind(message)
        .execute(&mut *tx)
        .await?;
    }
    // Sortie de `creating` : les deploiements qui attendaient la base
    // repartent tout de suite, ou echouent avec la raison (tache 13). La
    // raison n'est reprise que si elle est de la liste fixe du protocole ;
    // sinon « cause inconnue » (revue Q13, M4).
    if previous == "creating" && db_state != "creating" {
        let failure = (db_state == "failed")
            .then(|| message.and_then(database_messages::known).unwrap_or(""));
        readiness::settled(&mut tx, state, id, failure).await?;
    }
    tx.commit().await
}

/// Accuse `DatabaseRemoved` de l'agent `server` : le retrait de ce serveur
/// est clos. Un accuse sans retrait en attente (autre serveur, accuse
/// rejoue) est ignore.
pub async fn on_removed(state: &AppState, server: Uuid, id: Uuid) -> sqlx::Result<()> {
    let closed =
        sqlx::query("DELETE FROM database_removals WHERE database_id = $1 AND server_id = $2")
            .bind(id)
            .bind(server)
            .execute(&state.db)
            .await?
            .rows_affected();
    if closed == 0 {
        tracing::warn!(database = %id, %server, "accuse de retrait sans retrait en attente sur ce serveur : ignore");
    }
    Ok(())
}

async fn finish_op(conn: &mut PgConnection, op: Uuid, ok: bool, message: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE database_ops SET finished_at = now(), outcome = $2, message = $3 \
         WHERE id = $1 AND finished_at IS NULL",
    )
    .bind(op)
    .bind(if ok { "done" } else { "failed" })
    .bind((!ok).then_some(message))
    .execute(conn)
    .await?;
    Ok(())
}

/// Adopte le mot de passe de la rotation `op` : ouvert avec l'etiquette de
/// l'operation, rescelle avec celle de la base.
async fn adopt(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    op: Uuid,
    id: Uuid,
    sealed: &[u8],
) -> Result<(), DbError> {
    let password = store::open(secrets, &labels::database_op_password(op), sealed)?;
    let resealed = store::seal(
        secrets,
        &labels::database_password(id, Account::App),
        &password,
    )?;
    sqlx::query("UPDATE databases SET app_password_sealed = $2 WHERE id = $1")
        .bind(id)
        .bind(resealed)
        .execute(conn)
        .await?;
    Ok(())
}

/// Redeploiement de l'environnement lie apres une rotation (declencheur
/// `manual`, auteur de la rotation), sauf si un deploiement manuel ou hook
/// y attend deja (il lira la nouvelle valeur a son envoi).
async fn queue_redeploy(
    state: &AppState,
    conn: &mut PgConnection,
    link: &Link,
    actor: Uuid,
) -> sqlx::Result<()> {
    deployments::lock_environment(conn, link.environment_id).await?;
    let queued: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM deployments WHERE environment_id = $1 \
         AND status = 'queued' AND trigger IN ('manual', 'hook'))",
    )
    .bind(link.environment_id)
    .fetch_one(&mut *conn)
    .await?;
    if !queued {
        orchestrator::queue_manual(
            conn,
            link.project_id,
            link.environment_id,
            actor,
            orchestrator::now(state),
        )
        .await?;
    }
    Ok(())
}

/// Issue `DatabaseOpResult` de l'agent `server`, dans une seule
/// transaction :
/// - rotation `ok` : le mot de passe de l'operation devient celui de la
///   base, la variable geree est reecrite ([`link::rewrite_variable`]) et
///   l'environnement lie redeploye ;
/// - `!ok` : l'ancien mot de passe reste, l'operation est close en echec
///   (message de l'agent, d'une liste fixe ; sinon un texte fixe).
///
/// Rapport d'un autre serveur, operation inconnue ou deja close : ignore.
/// Audit `database.rotate.result` (`ok`, jamais de valeur).
pub async fn on_op_result(
    state: &AppState,
    server: Uuid,
    op: Uuid,
    id: Uuid,
    ok: bool,
    message: Option<String>,
) -> sqlx::Result<()> {
    let mut tx = state.db.begin().await?;
    if !owned_by(&mut tx, id, server, "issue d'operation").await? {
        return Ok(());
    }
    let row: Option<(String, Option<Vec<u8>>, Option<Uuid>)> = sqlx::query_as(
        "SELECT kind, password_sealed, requested_by FROM database_ops \
         WHERE id = $1 AND database_id = $2 AND finished_at IS NULL FOR UPDATE",
    )
    .bind(op)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((kind, sealed, requested_by)) = row else {
        tracing::debug!(database = %id, op = %op, "issue d'une operation inconnue ou close : ignoree");
        return Ok(());
    };
    let rotate = OpKind::parse(&kind) == Some(OpKind::Rotate);
    let mut done = ok;
    // Message de l'agent repris seulement s'il est de la liste fixe du
    // protocole (revue Q13, M4).
    let mut outcome_message = message
        .as_deref()
        .and_then(database_messages::known)
        .unwrap_or(OP_FAILED)
        .to_string();
    // Projet lie dont la variable geree a ete reecrite : masquage de ses
    // journaux a relire apres le commit (nouvelle valeur secrete).
    let mut rewritten = None;
    if ok && rotate {
        let adopted = match sealed.as_deref() {
            Some(sealed) => adopt(&mut tx, &state.secrets, op, id, sealed).await,
            None => Err(DbError::Seal),
        };
        match adopted {
            Ok(()) => {
                // Base (deja verrouillee), puis environnement : meme ordre
                // que le lien et la suppression.
                match link::rewrite_variable(
                    &mut tx,
                    &state.secrets,
                    id,
                    requested_by,
                    orchestrator::now(state),
                )
                .await
                {
                    Ok(project) => rewritten = project,
                    Err(DbError::Db(e)) => return Err(e),
                    Err(e) => {
                        // Rien n'est adopte : l'operation reste en attente,
                        // renvoyee et rejouee par l'agent, puis accusee de
                        // nouveau.
                        tracing::error!(database = %id, op = %op, "variable geree non reecrite ({e}) : rotation laissee en attente");
                        return Ok(());
                    }
                }
                let link = store::get(&mut tx, id).await?.and_then(|d| d.link);
                match (link, requested_by) {
                    (Some(link), Some(actor)) => {
                        queue_redeploy(state, &mut tx, &link, actor).await?;
                    }
                    (Some(_), None) => {
                        tracing::warn!(database = %id, "auteur de la rotation supprime : environnement lie a redeployer a la main");
                    }
                    (None, _) => {}
                }
            }
            Err(DbError::Db(e)) => return Err(e),
            Err(e) => {
                tracing::error!(database = %id, op = %op, "rotation accusee mais non adoptee ({e})");
                done = false;
                outcome_message = OP_UNREADABLE.to_string();
            }
        }
    }
    finish_op(&mut tx, op, done, &outcome_message).await?;
    let adopted = done && rotate;
    audit(
        &mut tx,
        None,
        result_action(&kind),
        json!({
            "database_id": id,
            "op_id": op,
            "ok": done,
            "requested_by": requested_by,
        }),
    )
    .await?;
    tx.commit().await?;
    if let Some(project) = rewritten {
        state.logs.invalidate(project);
    }
    // Le nouveau mot de passe est celui de la base : l'etat voulu repart, un
    // `EnsureDatabase` rejoue avec l'ancien ne peut plus le defaire (revue
    // Q09, I2). Au mieux : il repart aussi au prochain `State`.
    if adopted && let Err(e) = push(state, id).await {
        tracing::warn!(database = %id, "etat voulu apres rotation non envoye ({e}) : renvoye au prochain etat de l'agent");
    }
    Ok(())
}

async fn audit(
    conn: &mut PgConnection,
    actor: Option<Uuid>,
    action: &str,
    detail: serde_json::Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, $3, 'database', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(detail)
    .execute(conn)
    .await?;
    Ok(())
}

// --- Gestes -----------------------------------------------------------------

/// Apres le commit d'un changement de l'etat voulu : il part a l'agent, au
/// mieux. Le changement est fait, le geste reussit : une erreur d'envoi est
/// journalisee et l'etat repart au prochain `State` (revue Q09, M2).
async fn push_committed(state: &AppState, id: Uuid) {
    if let Err(e) = push(state, id).await {
        tracing::warn!(database = %id, "etat voulu non envoye ({e}) : renvoye au prochain etat de l'agent");
    }
}

/// Nouvelle operation `kind` sur la base `id` (une seule en attente :
/// [`DbError::OpPending`]), scellee et inscrite dans une transaction, puis
/// envoyee a l'agent s'il est connecte (sinon au prochain `State`).
async fn request(state: &AppState, id: Uuid, actor: Uuid, kind: OpKind) -> Result<Uuid, DbError> {
    let mut tx = state.db.begin().await?;
    let db = store::lock(&mut tx, id).await?.ok_or(DbError::NotFound)?;
    store::ensure_no_pending_op(&mut tx, id).await?;
    let op = Uuid::new_v4();
    let (sealed, order) = match kind {
        OpKind::Rotate => {
            let password = store::generate()?;
            let sealed = store::seal(&state.secrets, &labels::database_op_password(op), &password)?;
            (
                Some(sealed),
                DatabaseOpKind::RotatePassword {
                    password: env_value(password),
                },
            )
        }
        OpKind::Restart => (None, DatabaseOpKind::Restart),
    };
    let inserted = sqlx::query(
        "INSERT INTO database_ops (id, database_id, kind, password_sealed, requested_by) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(op)
    .bind(id)
    .bind(kind.as_str())
    .bind(sealed)
    .bind(actor)
    .execute(&mut *tx)
    .await;
    match inserted {
        Ok(_) => {}
        Err(e)
            if e.as_database_error().is_some_and(|d| {
                d.code().as_deref() == Some("23505")
                    && d.constraint() == Some("database_ops_one_pending")
            }) =>
        {
            return Err(DbError::OpPending);
        }
        Err(e) => return Err(DbError::Db(e)),
    }
    // Audit dans la transaction du geste : pas d'operation sans sa trace, et
    // une seule trace par operation (revue Q10, I1). Jamais de valeur.
    let (action, mut detail) = match kind {
        OpKind::Rotate => ("database.rotate", json!({ "account": "app" })),
        OpKind::Restart => ("database.restart", json!({})),
    };
    detail["database_id"] = json!(id);
    detail["name"] = json!(db.name);
    detail["engine"] = json!(db.engine.as_str());
    detail["version"] = json!(db.version);
    detail["server_id"] = json!(db.server_id);
    detail["op_id"] = json!(op);
    audit(&mut tx, Some(actor), action, detail).await?;
    tx.commit().await?;
    let order = ControlToAgent::DatabaseOp {
        op_id: op,
        database_id: DatabaseId(id),
        op: order,
    };
    // Operation inscrite : le geste reussit. Un envoi en echec est journalise
    // et l'operation repart au prochain `State` (revue Q10, M1).
    if let Err(e) = send_committed_op(state, db.server_id, (op, id, order)).await {
        tracing::warn!(database = %id, op = %op, "operation non envoyee ({}) : renvoyee au prochain etat de l'agent", DbError::Db(e));
    }
    Ok(op)
}

async fn send_committed_op(
    state: &AppState,
    server: Uuid,
    order: (Uuid, Uuid, ControlToAgent),
) -> sqlx::Result<()> {
    let mut conn = state.db.acquire().await?;
    send_op(state, &mut conn, server, order).await?;
    Ok(())
}

/// Rotation du mot de passe du compte application (D7) ; rend l'`op_id`.
pub async fn request_rotation(state: &AppState, id: Uuid, actor: Uuid) -> Result<Uuid, DbError> {
    request(state, id, actor, OpKind::Rotate).await
}

/// Redemarrage de la base et de ses replicas ; rend l'`op_id`.
pub async fn request_restart(state: &AppState, id: Uuid, actor: Uuid) -> Result<Uuid, DbError> {
    request(state, id, actor, OpKind::Restart).await
}

/// Supprime la base (D10) : la cascade emporte le lien, la variable geree,
/// les replicas et les operations ; l'environnement lie passe « a
/// appliquer » ; un retrait est inscrit pour son serveur et renvoye jusqu'a
/// l'accuse ([`on_removed`]). L'agent detache les conteneurs lies avant de
/// supprimer le reseau, puis efface le volume. Audit `database.delete`.
pub async fn delete(state: &AppState, id: Uuid, actor: Uuid) -> Result<(), DbError> {
    let mut tx = state.db.begin().await?;
    let db = store::lock(&mut tx, id).await?.ok_or(DbError::NotFound)?;
    // Avant la suppression : la ligne de l'environnement d'abord, comme sa
    // propre suppression (aucune attente croisee sur le lien).
    if let Some(link) = &db.link {
        variables::touch(&mut tx, link.environment_id, orchestrator::now(state)).await?;
        // Un deploiement qui attendait la base part sans elle (tache 13).
        if db.state == DbState::Creating {
            readiness::wake(&mut tx, link.environment_id).await?;
        }
    }
    sqlx::query("DELETE FROM databases WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO database_removals (database_id, server_id) \
         SELECT $1, s.id FROM servers s WHERE s.id = $2 AND s.revoked_at IS NULL \
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(db.server_id)
    .execute(&mut *tx)
    .await?;
    audit(
        &mut tx,
        Some(actor),
        "database.delete",
        json!({
            "database_id": id,
            "name": db.name,
            "engine": db.engine.as_str(),
            "version": db.version,
            "server_id": db.server_id,
            "project_id": db.link.as_ref().map(|l| l.project_id),
            "environment_id": db.link.as_ref().map(|l| l.environment_id),
        }),
    )
    .await?;
    tx.commit().await?;
    // Suppression faite : le retrait repart au prochain `State` si son envoi
    // echoue ici (revue Q10, M1).
    let sent = match state.db.acquire().await {
        Ok(mut conn) => send_removals(state, &mut conn, db.server_id).await,
        Err(e) => Err(e),
    };
    if let Err(e) = sent {
        tracing::warn!(database = %id, "retrait non envoye ({}) : renvoye au prochain etat de l'agent", DbError::Db(e));
    }
    Ok(())
}

/// Nombre de replicas voulus (PostgreSQL, `MAX_REPLICAS` au plus), refuse
/// pendant une operation (D15) ; l'etat voulu repart ensuite. Meme nombre :
/// rien a faire. Audit `database.replicas` dans la transaction du
/// changement (revue Q10, I1).
pub async fn set_replicas(
    state: &AppState,
    id: Uuid,
    count: u8,
    actor: Uuid,
) -> Result<(), DbError> {
    let mut tx = state.db.begin().await?;
    let db = store::lock(&mut tx, id).await?.ok_or(DbError::NotFound)?;
    if !db.engine.supports_replicas() {
        return Err(DbError::ReplicasUnsupported);
    }
    if count > MAX_REPLICAS {
        return Err(DbError::TooManyReplicas);
    }
    store::ensure_no_pending_op(&mut tx, id).await?;
    let previous = db.replicas.len();
    if previous == usize::from(count) {
        return Ok(());
    }
    audit(
        &mut tx,
        Some(actor),
        "database.replicas",
        json!({
            "database_id": id,
            "name": db.name,
            "engine": db.engine.as_str(),
            "version": db.version,
            "server_id": db.server_id,
            "previous_count": previous,
            "count": count,
        }),
    )
    .await?;
    let count = i16::from(count);
    sqlx::query("DELETE FROM database_replicas WHERE database_id = $1 AND replica_index > $2")
        .bind(id)
        .bind(count)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO database_replicas (database_id, replica_index) \
         SELECT $1, n::int2 FROM generate_series(1, $2::int4) AS n ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(i32::from(count))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    push_committed(state, id).await;
    Ok(())
}

/// Passe la base sur l'image du catalogue de sa version (« Mise a jour
/// disponible », D4), refuse pendant une operation (D15) ; meme image :
/// rien a faire. Audit `database.update_image` dans la transaction du
/// changement, sous le verrou de la ligne : deux appels simultanes n'en
/// ecrivent qu'un (revue Q10, I1).
pub async fn update_image(state: &AppState, id: Uuid, actor: Uuid) -> Result<(), DbError> {
    let mut tx = state.db.begin().await?;
    let db = store::lock(&mut tx, id).await?.ok_or(DbError::NotFound)?;
    store::ensure_no_pending_op(&mut tx, id).await?;
    let image = image_for(db.engine, &db.version).ok_or(DbError::UnknownVersion)?;
    if image == db.image {
        return Ok(());
    }
    sqlx::query("UPDATE databases SET image = $2 WHERE id = $1")
        .bind(id)
        .bind(image)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        Some(actor),
        "database.update_image",
        json!({
            "database_id": id,
            "name": db.name,
            "engine": db.engine.as_str(),
            "version": db.version,
            "server_id": db.server_id,
            "previous_image": db.image,
            "image": image,
        }),
    )
    .await?;
    tx.commit().await?;
    push_committed(state, id).await;
    Ok(())
}

/// Bases liees aux environnements `environments`, sans doublon, par
/// identifiant (relevees avant une suppression, pour [`push_unlinked`]).
pub async fn linked_to(conn: &mut PgConnection, environments: &[Uuid]) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT DISTINCT database_id FROM database_links WHERE environment_id = ANY($1) \
         ORDER BY database_id",
    )
    .bind(environments)
    .fetch_all(conn)
    .await
}

/// Une des bases liees a `environment` a une operation en attente (D15).
pub async fn linked_op_pending(conn: &mut PgConnection, environment: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM database_links l \
         JOIN database_ops o ON o.database_id = l.database_id AND o.finished_at IS NULL \
         WHERE l.environment_id = $1)",
    )
    .bind(environment)
    .fetch_one(conn)
    .await
}

/// Noms des bases placees sur `server`, par nom (refus de revocation).
pub async fn names_on(conn: &mut PgConnection, server: Uuid) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("SELECT name FROM databases WHERE server_id = $1 ORDER BY name")
        .bind(server)
        .fetch_all(conn)
        .await
}
