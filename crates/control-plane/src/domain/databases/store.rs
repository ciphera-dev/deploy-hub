//! Acces a la base du plan de controle pour les bases managees : creation
//! (nom, version, stockage, serveur, agent, mots de passe scelles), lecture,
//! verrou, ouverture des secrets, stockage, nom unique.
//!
//! Les fonctions qui verrouillent (`check_placeable`, [`lock`],
//! [`set_storage`]) attendent une connexion dans une transaction ouverte par
//! l'appelant : hors transaction, le verrou est rendu aussitot.

use std::collections::HashMap;

use api_types::projects::{GenerateSpec, SecretFormat};
use jiff::Timestamp;
use shared::databases::{Account, Engine, MAX_NAME_LEN, STORAGE_CHOICES_GB, image_for, valid_name};
use sqlx::PgConnection;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    Database, DbError, DbState, Link, MIN_AGENT_PROTO, NewDatabase, OpKind, PendingOp, Replica,
    Secrets,
};
use crate::domain::environments::{self, ServerRefusal};
use crate::domain::secret_gen;
use crate::secrets::{SecretBox, labels};

/// Longueur des mots de passe generes (`[A-Za-z0-9]`, `valid_password`).
const PASSWORD_LEN: u16 = 32;

/// Dernier suffixe d'unicite essaye par [`unique_name`] avant un suffixe
/// aleatoire.
const MAX_SUFFIX: u32 = 99;

/// Colonnes de [`Row`] : base, lien (environnement et projet), operation en
/// attente ; instants en microsecondes Unix. Tables aliasees `d`, `l`, `e`,
/// `p`, `o` (voir [`FROM`]).
const COLUMNS: &str = "d.id, d.name, d.engine, d.version, d.image, d.server_id, d.storage_gb, \
     d.state, d.state_message, d.used_bytes, d.connections, d.auto_created, \
     (extract(epoch FROM d.created_at) * 1000000)::int8 AS created_us, \
     e.project_id AS link_project_id, p.name AS link_project, \
     l.environment_id AS link_environment_id, e.name AS link_environment, \
     l.variable AS link_variable, \
     o.id AS op_id, o.kind AS op_kind, \
     (extract(epoch FROM o.requested_at) * 1000000)::int8 AS op_requested_us, \
     (extract(epoch FROM o.last_sent_at) * 1000000)::int8 AS op_sent_us";

const FROM: &str = "FROM databases d \
     LEFT JOIN database_links l ON l.database_id = d.id \
     LEFT JOIN environments e ON e.id = l.environment_id \
     LEFT JOIN projects p ON p.id = e.project_id \
     LEFT JOIN database_ops o ON o.database_id = d.id AND o.finished_at IS NULL";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    name: String,
    engine: String,
    version: String,
    image: String,
    server_id: Uuid,
    storage_gb: i32,
    state: String,
    state_message: Option<String>,
    used_bytes: Option<i64>,
    connections: Option<i32>,
    auto_created: bool,
    created_us: i64,
    link_project_id: Option<Uuid>,
    link_project: Option<String>,
    link_environment_id: Option<Uuid>,
    link_environment: Option<String>,
    link_variable: Option<String>,
    op_id: Option<Uuid>,
    op_kind: Option<String>,
    op_requested_us: Option<i64>,
    op_sent_us: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct ReplicaRow {
    database_id: Uuid,
    replica_index: i16,
    state: String,
    state_message: Option<String>,
}

fn decode<E>(e: E) -> sqlx::Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    sqlx::Error::Decode(Box::new(e))
}

fn bad_value(what: &'static str) -> sqlx::Error {
    sqlx::Error::Decode(what.into())
}

fn state(s: &str) -> sqlx::Result<DbState> {
    DbState::parse(s).ok_or_else(|| bad_value("etat de base inconnu"))
}

impl Row {
    fn into_database(self, replicas: Vec<Replica>) -> sqlx::Result<Database> {
        let link = match (
            self.link_project_id,
            self.link_project,
            self.link_environment_id,
            self.link_environment,
            self.link_variable,
        ) {
            (
                Some(project_id),
                Some(project),
                Some(environment_id),
                Some(environment),
                Some(variable),
            ) => Some(Link {
                project_id,
                project,
                environment_id,
                environment,
                variable,
            }),
            _ => None,
        };
        let pending_op = match (self.op_id, self.op_kind, self.op_requested_us) {
            (Some(id), Some(kind), Some(us)) => Some(PendingOp {
                id,
                kind: OpKind::parse(&kind).ok_or_else(|| bad_value("operation inconnue"))?,
                requested_at: Timestamp::from_microsecond(us).map_err(decode)?,
                sent_at: self
                    .op_sent_us
                    .map(Timestamp::from_microsecond)
                    .transpose()
                    .map_err(decode)?,
            }),
            _ => None,
        };
        Ok(Database {
            id: self.id,
            name: self.name,
            engine: Engine::parse(&self.engine).ok_or_else(|| bad_value("moteur inconnu"))?,
            version: self.version,
            image: self.image,
            server_id: self.server_id,
            storage_gb: self.storage_gb,
            state: state(&self.state)?,
            state_message: self.state_message,
            used_bytes: self.used_bytes,
            connections: self.connections,
            link,
            replicas,
            pending_op,
            auto_created: self.auto_created,
            created_at: Timestamp::from_microsecond(self.created_us).map_err(decode)?,
        })
    }
}

/// Replicas des bases `ids`, par base, dans l'ordre de leur numero.
async fn replicas_of(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> sqlx::Result<HashMap<Uuid, Vec<Replica>>> {
    let rows: Vec<ReplicaRow> = sqlx::query_as(
        "SELECT database_id, replica_index, state, state_message FROM database_replicas \
         WHERE database_id = ANY($1) ORDER BY database_id, replica_index",
    )
    .bind(ids)
    .fetch_all(conn)
    .await?;
    let mut out: HashMap<Uuid, Vec<Replica>> = HashMap::new();
    for r in rows {
        out.entry(r.database_id).or_default().push(Replica {
            index: u8::try_from(r.replica_index).map_err(decode)?,
            state: state(&r.state)?,
            state_message: r.state_message,
        });
    }
    Ok(out)
}

async fn assemble(conn: &mut PgConnection, rows: Vec<Row>) -> sqlx::Result<Vec<Database>> {
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut replicas = replicas_of(conn, &ids).await?;
    rows.into_iter()
        .map(|r| {
            let own = replicas.remove(&r.id).unwrap_or_default();
            r.into_database(own)
        })
        .collect()
}

/// Toutes les bases, par nom.
pub async fn list(conn: &mut PgConnection) -> sqlx::Result<Vec<Database>> {
    // Requete fixe : `COLUMNS` et `FROM` sont des constantes.
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} {FROM} ORDER BY d.name"
    )))
    .fetch_all(&mut *conn)
    .await?;
    assemble(conn, rows).await
}

/// Base `id`, sans verrou.
pub async fn get(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<Database>> {
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} {FROM} WHERE d.id = $1"
    )))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        Some(row) => Ok(assemble(conn, vec![row]).await?.pop()),
        None => Ok(None),
    }
}

/// Base `id`, ligne `databases` verrouillee (`FOR UPDATE`) jusqu'a la fin de
/// la transaction de l'appelant.
pub async fn lock(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<Database>> {
    let found: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM databases WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
    match found {
        Some(_) => get(conn, id).await,
        None => Ok(None),
    }
}

/// Serveur capable de faire tourner une base : agent deja connecte en
/// protocole >= 8 (`servers.proto_version` persiste, D12). Un serveur hors
/// ligne est juge sur la derniere version negociee.
pub async fn check_agent(conn: &mut PgConnection, server: Uuid) -> Result<(), DbError> {
    let proto: Option<Option<i32>> =
        sqlx::query_scalar("SELECT proto_version FROM servers WHERE id = $1")
            .bind(server)
            .fetch_optional(conn)
            .await?;
    match proto {
        None => Err(DbError::Server(ServerRefusal::Unknown)),
        Some(Some(v)) if v >= MIN_AGENT_PROTO => Ok(()),
        Some(_) => Err(DbError::AgentOutdated),
    }
}

/// Mot de passe neuf (`PASSWORD_LEN` caracteres `[A-Za-z0-9]`, OsRng).
pub(super) fn generate() -> Result<Zeroizing<String>, DbError> {
    secret_gen::generate(GenerateSpec {
        kind: SecretFormat::Alnum,
        length: PASSWORD_LEN,
    })
    .map_err(|_| DbError::Rng)
}

pub(super) fn seal(secrets: &SecretBox, label: &[u8], password: &str) -> Result<Vec<u8>, DbError> {
    secrets
        .seal_bound(label, password.as_bytes())
        .map_err(|_| DbError::Seal)
}

/// Code SQLSTATE `unique_violation` sur la contrainte `constraint`.
fn unique_on(e: &sqlx::Error, constraint: &str) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("23505") && d.constraint() == Some(constraint))
}

/// Cree une base `creating` : nom ([`valid_name`]), version du catalogue
/// ([`image_for`]), stockage propose, serveur placable puis agent v8 ; tire
/// et scelle les mots de passe (application, administration, et replication
/// pour PostgreSQL), chacun avec l'etiquette de sa colonne.
pub async fn create(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    new: NewDatabase<'_>,
) -> Result<Uuid, DbError> {
    if !valid_name(new.name) {
        return Err(DbError::InvalidName);
    }
    let image = image_for(new.engine, new.version).ok_or(DbError::UnknownVersion)?;
    if !STORAGE_CHOICES_GB.contains(&new.storage_gb) {
        return Err(DbError::InvalidStorage);
    }
    let storage_gb = i32::try_from(new.storage_gb).map_err(|_| DbError::InvalidStorage)?;
    environments::check_placeable(conn, new.server)
        .await?
        .map_err(DbError::Server)?;
    check_agent(conn, new.server).await?;

    let id = Uuid::new_v4();
    let app = seal(
        secrets,
        &labels::database_password(id, Account::App),
        &generate()?,
    )?;
    let admin = seal(
        secrets,
        &labels::database_password(id, Account::Admin),
        &generate()?,
    )?;
    let replication = if new.engine == Engine::Postgresql {
        Some(seal(
            secrets,
            &labels::database_password(id, Account::Replication),
            &generate()?,
        )?)
    } else {
        None
    };

    let inserted = sqlx::query(
        "INSERT INTO databases (id, name, engine, version, image, server_id, storage_gb, \
                                app_password_sealed, admin_password_sealed, \
                                replication_password_sealed, auto_created, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(id)
    .bind(new.name)
    .bind(new.engine.as_str())
    .bind(new.version)
    .bind(image)
    .bind(new.server)
    .bind(storage_gb)
    .bind(app)
    .bind(admin)
    .bind(replication)
    .bind(new.auto_created)
    .bind(new.actor)
    .execute(&mut *conn)
    .await;
    match inserted {
        Ok(_) => Ok(id),
        Err(e) if unique_on(&e, "databases_name_key") => Err(DbError::NameTaken),
        Err(e) => Err(DbError::Db(e)),
    }
}

pub(super) fn open(
    secrets: &SecretBox,
    label: &[u8],
    sealed: &[u8],
) -> Result<Zeroizing<String>, DbError> {
    let clear = secrets
        .open_bound(label, sealed)
        .map_err(|_| DbError::Seal)?;
    let text = std::str::from_utf8(&clear).map_err(|_| DbError::Seal)?;
    Ok(Zeroizing::new(text.to_owned()))
}

/// Mot de passe application, seul, de chaque base reliee a un environnement
/// de `project` (masquage des journaux du projet, revue Q12, M2). Un chiffre
/// illisible est ignore (jamais injecte), avec un avertissement sans valeur.
pub(crate) async fn linked_app_passwords(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    project: Uuid,
) -> sqlx::Result<Vec<Zeroizing<String>>> {
    let sealed: Vec<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT d.id, d.app_password_sealed FROM databases d \
         JOIN database_links l ON l.database_id = d.id \
         JOIN environments e ON e.id = l.environment_id \
         WHERE e.project_id = $1 ORDER BY d.id",
    )
    .bind(project)
    .fetch_all(conn)
    .await?;
    Ok(sealed
        .into_iter()
        .filter_map(
            |(id, b)| match open(secrets, &labels::database_password(id, Account::App), &b) {
                Ok(clear) => Some(clear),
                Err(_) => {
                    tracing::warn!(database = %id, "mot de passe de base illisible ignore pour le masquage");
                    None
                }
            },
        )
        .collect())
}

/// Chiffres des comptes application, administration et replication.
type SealedRow = (Vec<u8>, Vec<u8>, Option<Vec<u8>>);

/// Mots de passe en clair de la base, chacun ouvert avec l'etiquette de sa
/// colonne : un chiffre recopie d'une autre colonne ou d'une autre base est
/// illisible ([`DbError::Seal`]).
pub async fn open_secrets(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    id: Uuid,
) -> Result<Secrets, DbError> {
    let sealed: Option<SealedRow> = sqlx::query_as(
        "SELECT app_password_sealed, admin_password_sealed, replication_password_sealed \
         FROM databases WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?;
    let (app, admin, replication) = sealed.ok_or(DbError::NotFound)?;
    Ok(Secrets {
        app: open(secrets, &labels::database_password(id, Account::App), &app)?,
        admin: open(
            secrets,
            &labels::database_password(id, Account::Admin),
            &admin,
        )?,
        replication: replication
            .map(|r| {
                open(
                    secrets,
                    &labels::database_password(id, Account::Replication),
                    &r,
                )
            })
            .transpose()?,
    })
}

/// Chiffre du seul compte application de la base `id` (revelation, D13) :
/// les comptes administration et replication ne sont jamais lus ici.
pub async fn app_password_sealed(
    conn: &mut PgConnection,
    id: Uuid,
) -> sqlx::Result<Option<Vec<u8>>> {
    sqlx::query_scalar("SELECT app_password_sealed FROM databases WHERE id = $1")
        .bind(id)
        .fetch_optional(conn)
        .await
}

/// Mot de passe du compte application, ouvert avec l'etiquette de sa
/// colonne, au dernier moment (juste avant la reponse).
pub fn open_app_password(
    secrets: &SecretBox,
    id: Uuid,
    sealed: &[u8],
) -> Result<Zeroizing<String>, DbError> {
    open(
        secrets,
        &labels::database_password(id, Account::App),
        sealed,
    )
}

/// Refus de tout changement de spec pendant une operation en attente (D15).
pub async fn ensure_no_pending_op(conn: &mut PgConnection, id: Uuid) -> Result<(), DbError> {
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM database_ops WHERE database_id = $1 AND finished_at IS NULL)",
    )
    .bind(id)
    .fetch_one(conn)
    .await?;
    if pending {
        Err(DbError::OpPending)
    } else {
        Ok(())
    }
}

/// Nouveau stockage indicatif : taille proposee, jamais plus petite (D5),
/// refuse pendant une operation (D15). Meme taille : rien a faire.
pub async fn set_storage(
    conn: &mut PgConnection,
    id: Uuid,
    storage_gb: u32,
) -> Result<(), DbError> {
    let current: Option<i32> =
        sqlx::query_scalar("SELECT storage_gb FROM databases WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
    let current = current.ok_or(DbError::NotFound)?;
    if !STORAGE_CHOICES_GB.contains(&storage_gb) {
        return Err(DbError::InvalidStorage);
    }
    let wanted = i32::try_from(storage_gb).map_err(|_| DbError::InvalidStorage)?;
    if wanted == current {
        return Ok(());
    }
    if wanted < current {
        return Err(DbError::StorageShrink);
    }
    ensure_no_pending_op(conn, id).await?;
    sqlx::query("UPDATE databases SET storage_gb = $2 WHERE id = $1")
        .bind(id)
        .bind(wanted)
        .execute(conn)
        .await?;
    Ok(())
}

/// Projet de l'environnement relie a la base, s'il y en a un (accroche du
/// perimetre par projet, tranche 6).
pub async fn project_of(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT e.project_id FROM database_links l \
         JOIN environments e ON e.id = l.environment_id WHERE l.database_id = $1",
    )
    .bind(id)
    .fetch_optional(conn)
    .await
}

/// `base` coupe a `max` caracteres (ASCII), sans `-` final.
fn stem(base: &str, max: usize) -> String {
    let mut s: String = base.chars().take(max).collect();
    while s.ends_with('-') {
        s.pop();
    }
    s
}

/// Nom libre derive de `base` (deja valide, par exemple
/// `shared::databases::derived_name`) : `base`, puis `base-2` … `base-99`,
/// `base` coupe pour que le tout tienne en 31 caracteres ; au-dela, un
/// suffixe aleatoire de 6 caracteres hexadecimaux. Seuls les noms acceptes
/// par [`valid_name`] sont proposes. Le nom reste a reserver par
/// l'insertion (`NameTaken` en cas de course).
pub async fn unique_name(conn: &mut PgConnection, base: &str) -> sqlx::Result<String> {
    let mut candidates = vec![stem(base, MAX_NAME_LEN)];
    for n in 2..=MAX_SUFFIX {
        let suffix = format!("-{n}");
        candidates.push(format!(
            "{}{suffix}",
            stem(base, MAX_NAME_LEN - suffix.len())
        ));
    }
    candidates.retain(|c| valid_name(c));
    let taken: Vec<String> = sqlx::query_scalar("SELECT name FROM databases WHERE name = ANY($1)")
        .bind(&candidates)
        .fetch_all(&mut *conn)
        .await?;
    if let Some(free) = candidates.into_iter().find(|c| !taken.contains(c)) {
        return Ok(free);
    }
    loop {
        let hex = Uuid::new_v4().simple().to_string();
        let suffix = &hex[..6];
        let mut name = format!("{}-{suffix}", stem(base, MAX_NAME_LEN - 7));
        if !valid_name(&name) {
            name = format!("db-{suffix}");
        }
        let used: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM databases WHERE name = $1)")
                .bind(&name)
                .fetch_one(&mut *conn)
                .await?;
        if !used {
            return Ok(name);
        }
    }
}
