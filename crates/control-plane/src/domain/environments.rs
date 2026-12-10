//! Environnements d'un projet (v0.2, tranche 2) : creation avec copie des
//! reglages, branche suivie, serveur de placement.
//!
//! - Chaque environnement a son serveur (`environments.server_id`) : ses
//!   deploiements y partent. Une ligne restee sans serveur (base migree sans
//!   serveur local) recoit le serveur local au premier besoin
//!   ([`placed_server`]).
//! - Une branche par environnement, unique dans le projet (D4) : production
//!   suit `git_sources.branch`, les autres `environments.branch`. Un projet
//!   image n'a pas de branche.
//! - Un serveur revoque ou en drainage ne recoit pas de nouvel environnement
//!   (D2, [`check_placeable`]).
//! - A la creation, services et variables publiques sont copies depuis un
//!   environnement du projet (production par defaut) ; les secrets ne le
//!   sont que sur demande (D3), dechiffres avec la ligne source et
//!   rechiffres pour la nouvelle (`variables::Owner`), sinon leurs cles sont
//!   rendues « a fournir ». Ni domaine, ni confirmation d'argument de build,
//!   ni marque d'arret ne sont copies.

use std::fmt;

use jiff::Timestamp;
use shared::validate;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::domain::projects::store::PRODUCTION;
use crate::domain::variables::Owner;
use crate::secrets::SecretBox;

/// Environnements au plus par projet, production comprise.
pub const MAX_PER_PROJECT: i64 = 10;

/// Environnement d'un projet. `server_id` vide : aucun serveur n'a pu lui
/// etre attribue (base sans serveur local) ; il compte tout de meme dans
/// [`MAX_PER_PROJECT`]. `move_started_at` : `jiff::Timestamp` (le plan
/// ecrit `DateTime<Utc>` ; chrono n'est pas une dependance du plan de
/// controle, jiff l'est deja).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub server_id: Option<Uuid>,
    pub branch: Option<String>,
    pub moving_from: Option<Uuid>,
    pub move_started_at: Option<Timestamp>,
}

/// Serveur qui ne peut pas recevoir un nouvel environnement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerRefusal {
    Unknown,
    Revoked,
    Draining,
}

#[derive(Debug)]
pub enum EnvError {
    /// Projet ou environnement introuvable.
    NotFound,
    InvalidName,
    /// Branche invalide, absente pour un projet Git, ou donnee pour un
    /// projet image.
    InvalidBranch,
    NameTaken,
    TooMany,
    /// Branche deja suivie par un autre environnement du projet.
    BranchInUse,
    Server(ServerRefusal),
    /// 409 `production_environment`.
    Production,
    /// 409 `deployment_in_progress`.
    Busy,
    /// 409 `move_in_progress`.
    MoveInProgress,
    /// 409 `move_not_ready`.
    MoveNotReady,
    /// 409 `removal_pending`.
    RemovalPending,
    /// Secret illisible ou impossible a rechiffrer.
    Seal,
    Db(sqlx::Error),
}

impl fmt::Display for EnvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("environnement introuvable"),
            Self::InvalidName => f.write_str("nom d'environnement invalide"),
            Self::InvalidBranch => f.write_str("branche invalide"),
            Self::NameTaken => f.write_str("nom d'environnement deja pris"),
            Self::TooMany => write!(f, "{MAX_PER_PROJECT} environnements au plus par projet"),
            Self::BranchInUse => f.write_str("branche deja suivie par un autre environnement"),
            Self::Server(r) => write!(f, "serveur refuse : {r:?}"),
            Self::Production => f.write_str("environnement de production"),
            Self::Busy => f.write_str("deploiement en cours"),
            Self::MoveInProgress => f.write_str("deplacement en cours"),
            Self::MoveNotReady => f.write_str("deplacement pas encore pret"),
            Self::RemovalPending => f.write_str("retrait en attente"),
            Self::Seal => f.write_str("chiffrement impossible"),
            Self::Db(e) => write!(f, "{e}"),
        }
    }
}

impl From<sqlx::Error> for EnvError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

/// Environnement a creer.
#[derive(Debug, Clone, Copy)]
pub struct NewEnvironment<'a> {
    pub name: &'a str,
    pub server: Uuid,
    pub branch: Option<&'a str>,
    /// Environnement source des reglages (defaut : production).
    pub copy_from: Option<Uuid>,
    /// Copier aussi les secrets (D3 ; droit `Variables:Admin` verifie par
    /// l'appelant).
    pub copy_secrets: bool,
    pub actor: Uuid,
}

/// Issue d'une creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    pub id: Uuid,
    /// Variables copiees (publiques, et secrets si demande).
    pub copied_variables: u32,
    /// Cles des secrets non copies, triees : a fournir.
    pub secrets_to_provide: Vec<String>,
}

/// Colonnes de [`Row`] ; debut du deplacement en microsecondes Unix.
const COLUMNS: &str = "id, project_id, name, server_id, branch, moving_from, \
     (extract(epoch FROM move_started_at) * 1000000)::int8 AS move_started_us";

/// Ligne lue avant placement : `server_id` peut encore etre vide.
#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    project_id: Uuid,
    name: String,
    server_id: Option<Uuid>,
    branch: Option<String>,
    moving_from: Option<Uuid>,
    move_started_us: Option<i64>,
}

/// Expression SQL du serveur d'un environnement en lecture seule (colonne
/// `e.server_id` : la table `environments` doit porter l'alias `e`) : son
/// serveur, sinon le serveur local ou il sera place (voir
/// [`placed_server`]). Les lectures n'ecrivent jamais le placement.
pub const SERVER_OR_LOCAL: &str = "COALESCE(e.server_id, \
     (SELECT l.id FROM servers l WHERE l.kind = 'local' AND l.revoked_at IS NULL \
      ORDER BY l.created_at LIMIT 1))";

impl Row {
    /// Environnement ; ligne sans serveur placee d'abord sur le serveur
    /// local (sans serveur local, `server_id` reste vide).
    async fn placed(mut self, conn: &mut PgConnection) -> sqlx::Result<Environment> {
        if self.server_id.is_none() {
            self.server_id = placed_server(conn, self.id).await?;
        }
        self.into_environment()
    }

    fn into_environment(self) -> sqlx::Result<Environment> {
        let server_id = self.server_id;
        Ok(Environment {
            id: self.id,
            project_id: self.project_id,
            name: self.name,
            server_id,
            branch: self.branch,
            moving_from: self.moving_from,
            move_started_at: self
                .move_started_us
                .map(Timestamp::from_microsecond)
                .transpose()
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
        })
    }
}

/// Environnements du projet, du plus ancien au plus recent, tous rendus,
/// **sans rien ecrire** : une ligne sans serveur est montree sur le serveur
/// local ou elle sera placee ([`SERVER_OR_LOCAL`]) ; sans serveur local,
/// elle est rendue sans serveur (elle compte dans le plafond).
pub async fn list(conn: &mut PgConnection, project: Uuid) -> sqlx::Result<Vec<Environment>> {
    // Requete fixe : `SERVER_OR_LOCAL` est une constante.
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT e.id, e.project_id, e.name, {SERVER_OR_LOCAL} AS server_id, e.branch, \
                e.moving_from, \
                (extract(epoch FROM e.move_started_at) * 1000000)::int8 AS move_started_us \
         FROM environments e WHERE e.project_id = $1 ORDER BY e.created_at, e.name"
    )))
    .bind(project)
    .fetch_all(&mut *conn)
    .await?;
    rows.into_iter().map(Row::into_environment).collect()
}

/// Environnement `name` du projet. Chemins d'ecriture seulement : une
/// ligne sans serveur y est placee sur le serveur local
/// ([`placed_server`]) ; les lectures passent par [`list`].
pub async fn by_name(
    conn: &mut PgConnection,
    project: Uuid,
    name: &str,
) -> sqlx::Result<Option<Environment>> {
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM environments WHERE project_id = $1 AND name = $2"
    )))
    .bind(project)
    .bind(name)
    .fetch_optional(&mut *conn)
    .await?;
    match row {
        Some(row) => row.placed(conn).await.map(Some),
        None => Ok(None),
    }
}

/// Code SQLSTATE `unique_violation` sur la contrainte `constraint`.
fn unique_on(e: &sqlx::Error, constraint: &str) -> bool {
    e.as_database_error()
        .is_some_and(|d| d.code().as_deref() == Some("23505") && d.constraint() == Some(constraint))
}

/// Index unique `(project_id, name)` de `environments` (0011).
const NAME_KEY: &str = "environments_project_id_name_key";
/// Index unique `(project_id, branch)` (0051).
const BRANCH_KEY: &str = "environments_branch_per_project";

/// Verrouille le projet (creations et changements de branche en serie) et
/// rend sa branche de production : `Some(None)` pour un projet image,
/// `None` si le projet n'existe pas.
async fn lock_project(
    conn: &mut PgConnection,
    project: Uuid,
) -> sqlx::Result<Option<Option<String>>> {
    let locked: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM projects WHERE id = $1 FOR NO KEY UPDATE")
            .bind(project)
            .fetch_optional(&mut *conn)
            .await?;
    if locked.is_none() {
        return Ok(None);
    }
    let branch: Option<String> = sqlx::query_scalar(
        "SELECT g.branch FROM projects p LEFT JOIN git_sources g ON g.project_id = p.id \
         WHERE p.id = $1 AND p.source_kind = 'git'",
    )
    .bind(project)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    Ok(Some(branch))
}

/// Branche demandee, au regard de la source du projet (`production` :
/// branche de production d'un projet Git, `None` pour un projet image).
fn check_branch<'a>(
    branch: Option<&'a str>,
    production: Option<&str>,
) -> Result<Option<&'a str>, EnvError> {
    match (branch, production) {
        // Projet image : jamais de branche.
        (Some(_), None) => Err(EnvError::InvalidBranch),
        (None, None) => Ok(None),
        // Projet Git : branche obligatoire.
        (None, Some(_)) => Err(EnvError::InvalidBranch),
        (Some(b), Some(prod)) => {
            validate::branch(b).map_err(|_| EnvError::InvalidBranch)?;
            if b == prod {
                return Err(EnvError::BranchInUse);
            }
            Ok(Some(b))
        }
    }
}

/// Cree l'environnement `new.name` du projet, place sur `new.server`, avec
/// copie des reglages (voir le module). Dans la transaction de l'appelant,
/// qui l'annule en cas d'erreur.
pub async fn create(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    project: Uuid,
    new: NewEnvironment<'_>,
) -> Result<Created, EnvError> {
    create_with(conn, secrets, project, new, Uuid::new_v4).await
}

/// [`create`] avec le tirage des identifiants donne (tests : forcer un
/// debut d'identifiant deja pris dans le projet).
#[doc(hidden)]
pub async fn create_with(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    project: Uuid,
    new: NewEnvironment<'_>,
    draw: impl FnMut() -> Uuid,
) -> Result<Created, EnvError> {
    validate::name(new.name).map_err(|_| EnvError::InvalidName)?;
    if new.name == PRODUCTION {
        return Err(EnvError::NameTaken);
    }
    let production_branch = lock_project(conn, project)
        .await?
        .ok_or(EnvError::NotFound)?;
    let branch = check_branch(new.branch, production_branch.as_deref())?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM environments WHERE project_id = $1")
        .bind(project)
        .fetch_one(&mut *conn)
        .await?;
    if count >= MAX_PER_PROJECT {
        return Err(EnvError::TooMany);
    }
    placeable(conn, new.server)
        .await?
        .map_err(EnvError::Server)?;
    let source: Option<Uuid> = match new.copy_from {
        Some(id) => {
            sqlx::query_scalar("SELECT id FROM environments WHERE id = $1 AND project_id = $2")
                .bind(id)
                .bind(project)
                .fetch_optional(&mut *conn)
                .await?
        }
        None => {
            sqlx::query_scalar("SELECT id FROM environments WHERE project_id = $1 AND name = $2")
                .bind(project)
                .bind(PRODUCTION)
                .fetch_optional(&mut *conn)
                .await?
        }
    };
    let source = source.ok_or(EnvError::NotFound)?;

    let id = fresh_id(conn, project, draw).await?;
    // Point de reprise : un nom ou une branche deja pris est rendu comme
    // tel, la transaction de l'appelant reste utilisable.
    sqlx::query("SAVEPOINT environment_insert")
        .execute(&mut *conn)
        .await?;
    let inserted = sqlx::query(
        "INSERT INTO environments (id, project_id, name, server_id, branch, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(project)
    .bind(new.name)
    .bind(new.server)
    .bind(branch)
    .bind(new.actor)
    .execute(&mut *conn)
    .await;
    if let Err(e) = inserted {
        sqlx::query("ROLLBACK TO SAVEPOINT environment_insert")
            .execute(&mut *conn)
            .await?;
        return Err(if unique_on(&e, NAME_KEY) {
            EnvError::NameTaken
        } else if unique_on(&e, BRANCH_KEY) {
            EnvError::BranchInUse
        } else {
            e.into()
        });
    }
    sqlx::query("RELEASE SAVEPOINT environment_insert")
        .execute(&mut *conn)
        .await?;

    // Services et leurs reglages ; jamais la marque d'arret.
    sqlx::query(
        "INSERT INTO services (id, environment_id, name, internal_port, healthcheck_path, \
                               run_as, read_only_rootfs) \
         SELECT gen_random_uuid(), $2, name, internal_port, healthcheck_path, run_as, read_only_rootfs \
         FROM services WHERE environment_id = $1",
    )
    .bind(source)
    .bind(id)
    .execute(&mut *conn)
    .await?;

    let (copied, secrets_to_provide) =
        copy_variables(conn, secrets, source, id, new.copy_secrets, new.actor).await?;
    Ok(Created {
        id,
        copied_variables: copied,
        secrets_to_provide,
    })
}

/// Caracteres de l'identifiant d'un environnement repris dans le nom de
/// son projet Compose sur un noeud (`agent::docker::compose_project_name`).
const COMPOSE_PREFIX_LEN: usize = 8;

/// Debut de l'identifiant repris par le projet Compose de l'environnement.
fn compose_prefix(id: Uuid) -> String {
    let mut s = id.simple().to_string();
    s.truncate(COMPOSE_PREFIX_LEN);
    s
}

/// Tirages au plus pour trouver un identifiant libre : avec au plus
/// [`MAX_PER_PROJECT`] debuts pris sur 2^32, ne pas en trouver trahit un
/// generateur defaillant, pas la malchance.
const MAX_DRAWS: usize = 64;

/// Premier identifiant tire par `draw` dont le debut n'est pas deja pris
/// par un environnement du projet (`taken`) : deux environnements d'un
/// projet n'ont jamais le meme projet Compose sur un noeud. `None` apres
/// [`MAX_DRAWS`] tirages tous pris.
fn distinct_id(taken: &[String], mut draw: impl FnMut() -> Uuid) -> Option<Uuid> {
    (0..MAX_DRAWS)
        .map(|_| draw())
        .find(|id| !taken.contains(&compose_prefix(*id)))
}

/// Identifiant d'un nouvel environnement du projet (verrouille par
/// l'appelant) : voir [`distinct_id`].
async fn fresh_id(
    conn: &mut PgConnection,
    project: Uuid,
    draw: impl FnMut() -> Uuid,
) -> sqlx::Result<Uuid> {
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM environments WHERE project_id = $1")
        .bind(project)
        .fetch_all(&mut *conn)
        .await?;
    let taken: Vec<String> = ids.into_iter().map(compose_prefix).collect();
    distinct_id(&taken, draw).ok_or_else(|| {
        sqlx::Error::Protocol(format!(
            "aucun identifiant d'environnement libre apres {MAX_DRAWS} tirages"
        ))
    })
}

/// Variable d'un environnement telle qu'en base.
type VariableRow = (String, bool, Option<String>, Option<Vec<u8>>);

/// Copie les variables de `source` dans `target` : publiques toujours,
/// secrets si `with_secrets` (rechiffres pour leur nouvelle ligne). Rend le
/// nombre de variables copiees et les cles des secrets non copies (triees).
async fn copy_variables(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    source: Uuid,
    target: Uuid,
    with_secrets: bool,
    actor: Uuid,
) -> Result<(u32, Vec<String>), EnvError> {
    let rows: Vec<VariableRow> = sqlx::query_as(
        "SELECT key, secret, value, value_sealed FROM project_variables \
         WHERE environment_id = $1 ORDER BY key",
    )
    .bind(source)
    .fetch_all(&mut *conn)
    .await?;
    let mut copied = 0u32;
    let mut to_provide = Vec::new();
    for (key, secret, value, sealed) in rows {
        let (value, sealed) = match (secret, value, sealed) {
            (false, Some(value), _) => (Some(value), None),
            (true, _, Some(_)) if !with_secrets => {
                to_provide.push(key);
                continue;
            }
            (true, _, Some(sealed)) => {
                let clear = Owner::Project {
                    environment: source,
                    key: &key,
                }
                .open(secrets, &sealed)
                .map_err(|_| EnvError::Seal)?;
                let resealed = Owner::Project {
                    environment: target,
                    key: &key,
                }
                .seal(secrets, &clear)
                .map_err(|_| EnvError::Seal)?;
                (None, Some(resealed))
            }
            // Ligne incoherente (exclue par les contraintes de 0017).
            _ => continue,
        };
        sqlx::query(
            "INSERT INTO project_variables \
               (id, environment_id, key, secret, value, value_sealed, updated_by, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, now())",
        )
        .bind(Uuid::new_v4())
        .bind(target)
        .bind(&key)
        .bind(secret)
        .bind(value)
        .bind(sealed)
        .bind(actor)
        .execute(&mut *conn)
        .await?;
        copied += 1;
    }
    Ok((copied, to_provide))
}

/// Change la branche suivie par un environnement autre que production
/// (projet Git seulement ; unique dans le projet). A appeler dans une
/// transaction : le verrou du projet sert les changements en serie.
pub async fn set_branch(
    conn: &mut PgConnection,
    environment: Uuid,
    branch: &str,
) -> Result<(), EnvError> {
    let found: Option<(Uuid, String)> =
        sqlx::query_as("SELECT project_id, name FROM environments WHERE id = $1")
            .bind(environment)
            .fetch_optional(&mut *conn)
            .await?;
    let (project, name) = found.ok_or(EnvError::NotFound)?;
    if name == PRODUCTION {
        return Err(EnvError::Production);
    }
    let production_branch = lock_project(conn, project)
        .await?
        .ok_or(EnvError::NotFound)?;
    let branch = check_branch(Some(branch), production_branch.as_deref())?;
    // Sous le verrou du projet : la branche est relue avant l'ecriture ;
    // l'index unique reste le dernier rempart.
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM environments WHERE project_id = $1 AND branch = $2 AND id <> $3)",
    )
    .bind(project)
    .bind(branch)
    .bind(environment)
    .fetch_one(&mut *conn)
    .await?;
    if taken {
        return Err(EnvError::BranchInUse);
    }
    let updated = sqlx::query("UPDATE environments SET branch = $2 WHERE id = $1")
        .bind(environment)
        .bind(branch)
        .execute(&mut *conn)
        .await
        .map_err(|e| {
            if unique_on(&e, BRANCH_KEY) {
                EnvError::BranchInUse
            } else {
                e.into()
            }
        })?;
    if updated.rows_affected() == 0 {
        return Err(EnvError::NotFound);
    }
    Ok(())
}

/// La branche est-elle suivie par un environnement du projet autre que
/// production (D4) ? A verifier, projet verrouille, avant de changer la
/// branche de production (`git_sources.branch`).
pub async fn branch_taken(
    conn: &mut PgConnection,
    project: Uuid,
    branch: &str,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM environments WHERE project_id = $1 AND branch = $2)",
    )
    .bind(project)
    .bind(branch)
    .fetch_one(conn)
    .await
}

/// Branche suivie : `environments.branch`, sinon `git_sources.branch` pour
/// production.
pub async fn effective_branch(
    conn: &mut PgConnection,
    environment: Uuid,
) -> sqlx::Result<Option<String>> {
    let branch: Option<Option<String>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COALESCE(e.branch, CASE WHEN e.name = '{PRODUCTION}' THEN g.branch END) \
         FROM environments e LEFT JOIN git_sources g ON g.project_id = e.project_id \
         WHERE e.id = $1"
    )))
    .bind(environment)
    .fetch_optional(conn)
    .await?;
    Ok(branch.flatten())
}

/// Condition SQL (alias `e` : la ligne `environments`) : un deploiement de
/// l'environnement a reussi sur son serveur cible **depuis le debut** du
/// deplacement en cours. Un succes plus ancien sur ce serveur (retour vers
/// un serveur deja quitte, conteneurs supprimes depuis) ne compte pas.
/// Utilisee par la table des routes (le nouveau serveur sert a partir de
/// la) et par [`succeeded_on_target`] (« pret a terminer » du deplacement).
pub const SUCCEEDED_ON_TARGET: &str = "EXISTS (SELECT 1 FROM deployments x \
     WHERE x.environment_id = e.id \
       AND x.server_id = e.server_id \
       AND x.status = 'success' \
       AND x.created_at >= e.move_started_at)";

/// L'environnement, en cours de deplacement, a-t-il reussi un deploiement
/// sur son nouveau serveur depuis le debut du deplacement ? `false` hors
/// deplacement ou pour un environnement inconnu.
pub async fn succeeded_on_target(conn: &mut PgConnection, environment: Uuid) -> sqlx::Result<bool> {
    // Requete fixe : `SUCCEEDED_ON_TARGET` est une constante.
    let found: Option<bool> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT e.moving_from IS NOT NULL AND {SUCCEEDED_ON_TARGET} \
         FROM environments e WHERE e.id = $1"
    )))
    .bind(environment)
    .fetch_optional(conn)
    .await?;
    Ok(found.unwrap_or(false))
}

/// Serveur local non revoque, s'il existe.
async fn local_server(conn: &mut PgConnection) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM servers WHERE kind = 'local' AND revoked_at IS NULL \
         ORDER BY created_at LIMIT 1",
    )
    .fetch_optional(conn)
    .await
}

/// Serveur ou partent les nouveaux deploiements ; `NULL` → serveur local, écrit sous verrou.
///
/// La ligne de l'environnement est verrouillee (`FOR NO KEY UPDATE` : les
/// insertions qui la referencent n'attendent pas) jusqu'a la fin de la
/// transaction de l'appelant. Ordre des verrous : d'abord le verrou
/// consultatif de deploiement de l'environnement, puis cette ligne. `None` : environnement inconnu, ou
/// sans serveur et sans serveur local.
pub async fn placed_server(
    conn: &mut PgConnection,
    environment: Uuid,
) -> sqlx::Result<Option<Uuid>> {
    let current: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT server_id FROM environments WHERE id = $1 FOR NO KEY UPDATE")
            .bind(environment)
            .fetch_optional(&mut *conn)
            .await?;
    match current {
        None => Ok(None),
        Some(Some(server)) => Ok(Some(server)),
        Some(None) => {
            let Some(local) = local_server(conn).await? else {
                return Ok(None);
            };
            // Seulement si la ligne est toujours sans serveur : hors
            // transaction, le verrou du `SELECT` est deja relache, et un
            // placement concurrent n'est jamais ecrase.
            let placed: Option<Uuid> = sqlx::query_scalar(
                "UPDATE environments SET server_id = $2 WHERE id = $1 AND server_id IS NULL \
                 RETURNING server_id",
            )
            .bind(environment)
            .bind(local)
            .fetch_optional(&mut *conn)
            .await?;
            if placed.is_some() {
                tracing::info!(environment_id = %environment, server_id = %local,
                    "environnement sans serveur place sur le serveur local");
                return Ok(placed);
            }
            // Place entre-temps (ou supprime) : valeur effective.
            let effective: Option<Option<Uuid>> =
                sqlx::query_scalar("SELECT server_id FROM environments WHERE id = $1")
                    .bind(environment)
                    .fetch_optional(&mut *conn)
                    .await?;
            Ok(effective.flatten())
        }
    }
}

/// Serveur d'un nouvel environnement (production d'un projet cree) : comme
/// les deploiements de la v0.1, le serveur local, sinon le plus ancien
/// serveur ni revoque ni en drainage ; `None` s'il n'y en a aucun (la ligne
/// sera placee par [`placed_server`]).
///
/// La ligne du serveur choisi est verrouillee en partage (`FOR SHARE`)
/// jusqu'a la fin de la transaction : une revocation ou un drainage
/// concurrent attend l'insertion de l'environnement. Si le serveur vu a ete
/// revoque ou draine pendant l'attente, PostgreSQL ne rend aucune ligne
/// (`LIMIT` evalue avant le verrou) : le choix est refait une fois.
pub async fn default_server(conn: &mut PgConnection) -> sqlx::Result<Option<Uuid>> {
    for _ in 0..2 {
        let server: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM servers WHERE revoked_at IS NULL AND draining_at IS NULL \
             ORDER BY (kind = 'local') DESC, created_at LIMIT 1 FOR SHARE",
        )
        .fetch_optional(&mut *conn)
        .await?;
        if server.is_some() {
            return Ok(server);
        }
    }
    Ok(None)
}

/// [`check_placeable`] avec l'erreur de base de donnees a part. La ligne
/// du serveur est verrouillee en partage (`FOR SHARE`) jusqu'a la fin de la
/// transaction : une revocation ou un drainage concurrent attend.
async fn placeable(
    conn: &mut PgConnection,
    server: Uuid,
) -> sqlx::Result<Result<(), ServerRefusal>> {
    let state: Option<(bool, bool)> = sqlx::query_as(
        "SELECT revoked_at IS NOT NULL, draining_at IS NOT NULL FROM servers \
         WHERE id = $1 FOR SHARE",
    )
    .bind(server)
    .fetch_optional(conn)
    .await?;
    Ok(match state {
        None => Err(ServerRefusal::Unknown),
        Some((true, _)) => Err(ServerRefusal::Revoked),
        Some((false, true)) => Err(ServerRefusal::Draining),
        Some((false, false)) => Ok(()),
    })
}

/// Le serveur peut recevoir un nouvel environnement : connu, ni revoque ni
/// en drainage (D2). Une erreur de base de donnees est journalisee et rendue
/// comme un serveur inconnu.
pub async fn check_placeable(conn: &mut PgConnection, server: Uuid) -> Result<(), ServerRefusal> {
    match placeable(conn, server).await {
        Ok(verdict) => verdict,
        Err(e) => {
            tracing::error!(server_id = %server, "lecture du serveur de placement : {e}");
            Err(ServerRefusal::Unknown)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_prefix_is_the_start_of_the_uuid() {
        let id = Uuid::parse_str("0123abcd-ef45-4789-8abc-def012345678").unwrap();
        assert_eq!(compose_prefix(id), "0123abcd");
    }

    /// Un identifiant dont le debut est deja pris dans le projet est
    /// retire jusqu'a en trouver un libre.
    #[test]
    fn identifier_with_a_taken_prefix_is_drawn_again() {
        let taken_id = Uuid::parse_str("0123abcd-0000-4000-8000-000000000001").unwrap();
        let clash = Uuid::parse_str("0123abcd-ffff-4fff-8fff-ffffffffffff").unwrap();
        let free = Uuid::parse_str("99990000-0000-4000-8000-000000000002").unwrap();
        let mut draws = vec![free, clash, clash];
        let mut calls = 0;
        let id = distinct_id(&[compose_prefix(taken_id)], || {
            calls += 1;
            draws.pop().unwrap()
        });
        assert_eq!(id, Some(free));
        assert_eq!(calls, 3);
        // Rien de pris : le premier tirage.
        assert_eq!(distinct_id(&[], || clash), Some(clash));
    }

    /// Le tirage est borne : un generateur qui ne rend que des debuts pris
    /// n'est pas appele sans fin.
    #[test]
    fn drawing_gives_up_after_a_bounded_number_of_tries() {
        let taken_id = Uuid::parse_str("0123abcd-0000-4000-8000-000000000001").unwrap();
        let clash = Uuid::parse_str("0123abcd-ffff-4fff-8fff-ffffffffffff").unwrap();
        let mut calls = 0;
        let id = distinct_id(&[compose_prefix(taken_id)], || {
            calls += 1;
            clash
        });
        assert_eq!(id, None);
        assert_eq!(calls, MAX_DRAWS);
    }
}
