//! Environnements d'un projet (v0.2, tranche 2) : creation avec copie des
//! reglages, branche suivie, serveur de placement, deplacement en deux
//! temps et suppression.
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
//! - Deplacement en deux temps (tache 8) : [`start_move`] place
//!   l'environnement sur le nouveau serveur et y met un deploiement en
//!   file, l'ancien serveur servant toujours ; [`finish_move`], une fois un
//!   deploiement reussi sur le nouveau, retire l'environnement de l'ancien
//!   (`RemoveEnvironment`) ; [`cancel_move`] le ramene. [`delete`] le retire
//!   de tous les serveurs ou il a tourne. Les retraits attendent l'accuse de
//!   l'agent ([`send_removals`], [`removed`]) ; les volumes gardes sont
//!   signales (`environment_leftovers`, D6).
//! - Ordre des verrous de chaque geste (P06) : ligne du projet, verrou
//!   consultatif de deploiement de l'environnement, ligne de
//!   l'environnement.

use std::fmt;

use jiff::Timestamp;
use proto::ControlToAgent;
use serde_json::json;
use shared::ids::{DeploymentId, EnvironmentId, ProjectId, ServerId};
use shared::validate;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::agents::registry::SendError;
use crate::domain::databases;
use crate::domain::deployments::{orchestrator, retention};
use crate::domain::domains;
use crate::domain::projects::store::PRODUCTION;
use crate::domain::variables::Owner;
use crate::secrets::SecretBox;
use crate::state::AppState;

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
    /// 409 `same_server` : deplacement vers le serveur actuel.
    SameServer,
    /// 409 `server_offline` : agent du serveur de destination absent (D7).
    ServerOffline,
    /// 409 `not_moving` : aucun deplacement en cours.
    NotMoving,
    /// 409 `environment_has_database` : environnement relie a une base
    /// managee, qui ne se deplace pas avec lui (D10).
    EnvironmentHasDatabase,
    /// 409 `op_pending` : une base reliee a une operation en attente (D15).
    OpPending,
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
            Self::SameServer => f.write_str("deja sur ce serveur"),
            Self::ServerOffline => f.write_str("serveur hors ligne"),
            Self::NotMoving => f.write_str("aucun deplacement en cours"),
            Self::EnvironmentHasDatabase => f.write_str("environnement relie a une base"),
            Self::OpPending => f.write_str("operation en attente sur une base reliee"),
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
    /// Cles des variables gerees par une base de la source, jamais copiees
    /// (triees, I11).
    pub not_copied_managed: Vec<String>,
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
    check_placeable(conn, new.server)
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
    // Domaine genere : reglage de la source, comme les autres.
    let inserted = sqlx::query(
        "INSERT INTO environments (id, project_id, name, server_id, branch, created_by, \
                                   generated_domain) \
         SELECT $1, $2, $3, $4, $5, $6, s.generated_domain FROM environments s WHERE s.id = $7",
    )
    .bind(id)
    .bind(project)
    .bind(new.name)
    .bind(new.server)
    .bind(branch)
    .bind(new.actor)
    .bind(source)
    .execute(&mut *conn)
    .await;
    let inserted = match inserted {
        Ok(done) => done.rows_affected(),
        Err(e) => {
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
    };
    sqlx::query("RELEASE SAVEPOINT environment_insert")
        .execute(&mut *conn)
        .await?;
    // Source disparue (impossible tant que le projet est verrouille) : rien
    // n'a ete insere, jamais un faux succes (revue P13a, m1).
    if inserted != 1 {
        return Err(EnvError::NotFound);
    }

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
    // Variables gerees par une base de la source : jamais copiees (elles
    // donneraient a ce nouvel environnement l'URL d'une base qui n'est pas
    // la sienne, et dont il ne rejoint pas le reseau).
    let not_copied_managed: Vec<String> = sqlx::query_scalar(
        "SELECT key FROM project_variables WHERE environment_id = $1 \
         AND database_id IS NOT NULL ORDER BY key",
    )
    .bind(source)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Created {
        id,
        copied_variables: copied,
        secrets_to_provide,
        not_copied_managed,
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
/// secrets si `with_secrets` (rechiffres pour leur nouvelle ligne), jamais
/// une variable geree par une base (I11). Rend le nombre de variables
/// copiees et les cles des secrets non copies (triees).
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
         WHERE environment_id = $1 AND database_id IS NULL ORDER BY key",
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

/// Sous-requete SQL : identifiant du deploiement qui sert l'environnement
/// designe par l'expression SQL `environment` (`$1`, `e.id`…, toujours une
/// expression fixe du code, jamais une donnee), ou `NULL`. Seule source de
/// verite du « deploiement servi » : statut, services, badge « actuel »,
/// journaux, variables non appliquees, Redemarrer et Arreter.
///
/// C'est le dernier succes (par `finished_at`) qui n'est pas nettoye et a
/// ete fait sur le serveur courant de l'environnement ([`SERVER_OR_LOCAL`])
/// ou, pendant un deplacement, sur le serveur quitte (`moving_from`, qui
/// sert jusqu'a la fin du deplacement). Un succes sans serveur (enregistre
/// avant la v0.2) compte pour le serveur courant, comme dans la retention.
/// Un succes sur un serveur quitte (deplacement termine ou annule) ne
/// compte plus : ses conteneurs sont retires ou en cours de retrait.
///
/// Alias internes prefixes `sv_` : l'expression peut viser les alias de la
/// requete englobante (`d`, `e`, `s`…) sans etre masquee.
pub fn served(environment: &str) -> String {
    let on_server = on_serving_server("sv_d", "sv_e");
    format!(
        "(SELECT sv_d.id FROM deployments sv_d \
          JOIN environments sv_e ON sv_e.id = sv_d.environment_id \
          WHERE sv_d.environment_id = {environment} AND sv_d.status = 'success' \
            AND sv_d.cleaned_at IS NULL AND {on_server} \
          ORDER BY sv_d.finished_at DESC, sv_d.number DESC LIMIT 1)"
    )
}

/// Condition SQL : le deploiement d'alias `deployment` a ete fait sur un
/// serveur qui sert l'environnement d'alias `environment` (son serveur
/// courant, [`SERVER_OR_LOCAL`], ou pendant un deplacement le serveur
/// quitte ; sans serveur : enregistre avant la v0.2, compte pour le serveur
/// courant). Meme regle que [`served`]. Alias fixes du code, jamais une
/// donnee.
pub fn on_serving_server(deployment: &str, environment: &str) -> String {
    let current = SERVER_OR_LOCAL.replace("e.server_id", &format!("{environment}.server_id"));
    format!(
        "({deployment}.server_id IS NULL OR {deployment}.server_id = {environment}.moving_from \
          OR {deployment}.server_id = {current})"
    )
}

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
/// concurrent attend l'insertion de l'environnement. Si le serveur vu est
/// revoque ou draine pendant cette attente, PostgreSQL relit la ligne,
/// l'ecarte et ne rend aucune ligne (`LIMIT` est evalue avant le verrou,
/// aucune autre n'est essayee) : `None`, et l'environnement recevra le
/// serveur local au premier besoin ([`placed_server`]). Jamais un serveur
/// revoque ou draine.
pub async fn default_server(conn: &mut PgConnection) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM servers WHERE revoked_at IS NULL AND draining_at IS NULL \
         ORDER BY (kind = 'local') DESC, created_at LIMIT 1 FOR SHARE",
    )
    .fetch_optional(conn)
    .await
}

/// Le serveur peut recevoir un nouvel environnement : connu, ni revoque ni
/// en drainage (D2). La ligne du serveur est verrouillee en partage
/// (`FOR SHARE`) jusqu'a la fin de la transaction : une revocation ou un
/// drainage concurrent attend. Une erreur de base de donnees remonte telle
/// quelle (precision P02 : jamais rendue comme un serveur inconnu).
pub async fn check_placeable(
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

// --- Deplacement, suppression, retraits (tache 8) -------------------------

/// Geste sur un environnement : controle commun au precontrole (avant la
/// confirmation renforcee, [`check`]) et a l'operation elle-meme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Demarrer le deplacement vers ce serveur.
    Move {
        to: Uuid,
    },
    Finish,
    Cancel,
    Delete,
}

/// Raison d'un retrait d'environnement (`environment_removals.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    Deleted,
    Moved,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::Moved => "moved",
        }
    }
}

/// Condition SQL : le deploiement (alias implicite, table `deployments`) a
/// recu au moins un ordre d'un agent.
const DISPATCHED: &str = "(build_sent_at IS NOT NULL OR deploy_sent_at IS NOT NULL)";

/// Verrouille l'environnement pour un geste, dans l'ordre fixe (P06) :
/// ligne du projet, verrou consultatif de deploiement de l'environnement,
/// ligne de l'environnement ([`placed_server`], qui place une ligne restee
/// sans serveur). Rend l'environnement relu sous ces verrous.
async fn lock(conn: &mut PgConnection, environment: Uuid) -> Result<Environment, EnvError> {
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM environments WHERE id = $1")
            .bind(environment)
            .fetch_optional(&mut *conn)
            .await?;
    let project = project.ok_or(EnvError::NotFound)?;
    let locked: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM projects WHERE id = $1 FOR NO KEY UPDATE")
            .bind(project)
            .fetch_optional(&mut *conn)
            .await?;
    locked.ok_or(EnvError::NotFound)?;
    crate::domain::deployments::lock_environment(conn, environment).await?;
    placed_server(conn, environment).await?;
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM environments WHERE id = $1 AND project_id = $2"
    )))
    .bind(environment)
    .bind(project)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.ok_or(EnvError::NotFound)?.into_environment()?)
}

/// Un deploiement de l'environnement est en file ou en cours.
async fn busy(conn: &mut PgConnection, environment: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM deployments WHERE environment_id = $1 \
         AND status IN ('queued', 'running'))",
    )
    .bind(environment)
    .fetch_one(conn)
    .await
}

/// Un retrait de l'environnement attend l'accuse de `server`.
async fn removal_pending(
    conn: &mut PgConnection,
    environment: Uuid,
    server: Uuid,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM environment_removals \
         WHERE environment_id = $1 AND server_id = $2)",
    )
    .bind(environment)
    .bind(server)
    .fetch_one(conn)
    .await
}

/// Regles du geste `op` sur `env` (verrouille par [`lock`]).
async fn validate(
    state: &AppState,
    conn: &mut PgConnection,
    env: &Environment,
    op: Op,
) -> Result<(), EnvError> {
    match op {
        Op::Move { to } => {
            if env.moving_from.is_some() {
                return Err(EnvError::MoveInProgress);
            }
            if env.server_id == Some(to) {
                return Err(EnvError::SameServer);
            }
            // D10 : la base reste sur son serveur ; delier d'abord.
            if !databases::ops::linked_to(conn, &[env.id]).await?.is_empty() {
                return Err(EnvError::EnvironmentHasDatabase);
            }
            check_placeable(conn, to).await?.map_err(EnvError::Server)?;
            if busy(conn, env.id).await? {
                return Err(EnvError::Busy);
            }
            // Retrait d'un passage precedent pas encore confirme : le
            // retrait en retard effacerait le nouveau deploiement.
            if removal_pending(conn, env.id, to).await? {
                return Err(EnvError::RemovalPending);
            }
            // D7 : un geste manuel vers un agent absent est refuse.
            if !state.agents.is_connected(ServerId(to)) {
                return Err(EnvError::ServerOffline);
            }
        }
        Op::Finish => {
            if env.moving_from.is_none() {
                return Err(EnvError::NotMoving);
            }
            if !succeeded_on_target(conn, env.id).await? {
                return Err(EnvError::MoveNotReady);
            }
        }
        Op::Cancel => {
            if env.moving_from.is_none() {
                return Err(EnvError::NotMoving);
            }
            if busy(conn, env.id).await? {
                return Err(EnvError::Busy);
            }
        }
        Op::Delete => {
            if env.name == PRODUCTION {
                return Err(EnvError::Production);
            }
            if busy(conn, env.id).await? {
                return Err(EnvError::Busy);
            }
            // D15 : le lien ne tombe pas pendant une rotation.
            if databases::ops::linked_op_pending(conn, env.id).await? {
                return Err(EnvError::OpPending);
            }
        }
    }
    Ok(())
}

/// Precontrole du geste `op` (avant la confirmation renforcee : une demande
/// refusee ne coute aucun essai) : memes verrous et memes regles que
/// l'operation, puis la transaction est annulee. Refait par l'operation.
pub async fn check(state: &AppState, environment: Uuid, op: Op) -> Result<(), EnvError> {
    let mut tx = state.db.begin().await?;
    let env = lock(&mut tx, environment).await?;
    validate(state, &mut tx, &env, op).await?;
    tx.rollback().await?;
    Ok(())
}

async fn audit_env(
    conn: &mut PgConnection,
    actor: Uuid,
    action: &str,
    detail: serde_json::Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, $3, 'environment', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(detail)
    .execute(conn)
    .await?;
    Ok(())
}

/// Hotes des domaines de l'environnement.
async fn hosts_of(conn: &mut PgConnection, environment: Uuid) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("SELECT host FROM domains WHERE environment_id = $1 ORDER BY host")
        .bind(environment)
        .fetch_all(conn)
        .await
}

/// Certificats de `hosts` retires du proxy de `server` seulement (au
/// mieux : un agent absent garde le fichier chiffre, sans route qui le
/// serve).
fn remove_certificates_on(state: &AppState, server: Uuid, hosts: &[String]) {
    for host in hosts {
        let order = ControlToAgent::RemoveCertificate { host: host.clone() };
        if let Err(e) = state.agents.send(ServerId(server), order) {
            tracing::warn!(%server, %host, "certificat non retire : {e}");
        }
    }
}

/// Demarre le deplacement de l'environnement vers `to` : l'environnement
/// y est place (`server_id`), l'ancien serveur note (`moving_from`) et un
/// deploiement manuel mis en file, qui partira vers `to`. L'ancien serveur
/// sert jusqu'a la fin ([`finish_move`]) ; le nouveau des qu'un deploiement
/// y a reussi ([`SUCCEEDED_ON_TARGET`]). Le domaine genere garde l'IP de
/// l'ancien serveur jusqu'a la fin (reste m3 de P04).
///
/// Refus : [`EnvError::MoveInProgress`], [`EnvError::SameServer`],
/// [`EnvError::Server`] (inconnu, revoque, en drainage), [`EnvError::Busy`],
/// [`EnvError::RemovalPending`] (retrait d'un passage precedent sur `to`
/// pas encore confirme), [`EnvError::ServerOffline`]. Audit
/// `environment.move.start`.
pub async fn start_move(
    state: &AppState,
    environment: Uuid,
    to: Uuid,
    actor: Uuid,
) -> Result<(), EnvError> {
    let mut tx = state.db.begin().await?;
    let env = lock(&mut tx, environment).await?;
    validate(state, &mut tx, &env, Op::Move { to }).await?;
    // Meme horloge que la date du deploiement mis en file : le succes de
    // ce deploiement compte pour le deplacement (`created_at >=
    // move_started_at`).
    let at = orchestrator::now(state);
    sqlx::query(
        "UPDATE environments SET moving_from = server_id, server_id = $2, \
         move_started_at = CASE WHEN server_id IS NULL THEN NULL \
                                ELSE to_timestamp($3::float8) END \
         WHERE id = $1",
    )
    .bind(environment)
    .bind(to)
    .bind(at)
    .execute(&mut *tx)
    .await?;
    // Volumes laisses sur `to` par un passage precedent : de nouveau ceux
    // de l'environnement.
    sqlx::query("DELETE FROM environment_leftovers WHERE environment_id = $1 AND server_id = $2")
        .bind(environment)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    let deployment =
        orchestrator::queue_manual(&mut tx, env.project_id, environment, actor, at).await?;
    if env.server_id.is_none() {
        // Simple placement (aucun serveur avant) : domaine genere avec
        // l'IP du serveur choisi.
        domains::ensure_generated(&mut tx, &state.cfg, environment, false).await?;
    }
    audit_env(
        &mut tx,
        actor,
        "environment.move.start",
        json!({
            "project_id": env.project_id,
            "environment_id": environment,
            "environment": env.name,
            "from": env.server_id,
            "to": to,
            "deployment_id": deployment,
        }),
    )
    .await?;
    tx.commit().await?;
    domains::push_routes(state).await;
    Ok(())
}

/// Termine le deplacement, une fois un deploiement reussi sur le nouveau
/// serveur ([`EnvError::MoveNotReady`] sinon ; [`EnvError::NotMoving`]
/// hors deplacement) : l'ancien serveur ne sert plus, le domaine genere est
/// recree avec l'IP du nouveau (certificat demande tout de suite : geste
/// d'administrateur confirme, decision P13a), et l'environnement est retire
/// de l'ancien
/// (`RemoveEnvironment`, volumes seulement avec `purge_volumes` ; sinon ils
/// restent, signales). Audit `environment.move.finish`.
pub async fn finish_move(
    state: &AppState,
    environment: Uuid,
    purge_volumes: bool,
    actor: Uuid,
) -> Result<(), EnvError> {
    let mut tx = state.db.begin().await?;
    let env = lock(&mut tx, environment).await?;
    validate(state, &mut tx, &env, Op::Finish).await?;
    let (Some(old), Some(new)) = (env.moving_from, env.server_id) else {
        return Err(EnvError::NotMoving);
    };
    sqlx::query("UPDATE environments SET moving_from = NULL, move_started_at = NULL WHERE id = $1")
        .bind(environment)
        .execute(&mut *tx)
        .await?;
    let removed_hosts =
        domains::regenerate_environment(&mut tx, &state.cfg, environment, true).await?;
    queue_removal(&mut tx, environment, old, purge_volumes, Reason::Moved).await?;
    let hosts = hosts_of(&mut tx, environment).await?;
    audit_env(
        &mut tx,
        actor,
        "environment.move.finish",
        json!({
            "project_id": env.project_id,
            "environment_id": environment,
            "environment": env.name,
            "from": old,
            "to": new,
            "purge_volumes": purge_volumes,
        }),
    )
    .await?;
    tx.commit().await?;
    if let Err(e) = send_removals(state, old).await {
        tracing::error!(error = %e, server = %old, "retraits d'environnement non envoyes : renvoyes a la reconnexion");
    }
    domains::push_routes(state).await;
    // L'ancien serveur ne sert plus aucun domaine de l'environnement.
    remove_certificates_on(state, old, &hosts);
    domains::remove_certificates(state, &removed_hosts);
    Ok(())
}

/// Annule le deplacement ([`EnvError::NotMoving`] hors deplacement,
/// [`EnvError::Busy`] pendant un deploiement) : l'environnement revient
/// sur l'ancien serveur, qui n'a jamais cesse de servir ; ce qui a ete
/// deploye sur le nouveau en est retire (`RemoveEnvironment` sans purge :
/// ses volumes y restent, signales). Audit `environment.move.cancel`.
pub async fn cancel_move(state: &AppState, environment: Uuid, actor: Uuid) -> Result<(), EnvError> {
    let mut tx = state.db.begin().await?;
    let env = lock(&mut tx, environment).await?;
    validate(state, &mut tx, &env, Op::Cancel).await?;
    let (Some(back), Some(left)) = (env.moving_from, env.server_id) else {
        return Err(EnvError::NotMoving);
    };
    sqlx::query(
        "UPDATE environments SET server_id = moving_from, moving_from = NULL, \
         move_started_at = NULL WHERE id = $1",
    )
    .bind(environment)
    .execute(&mut *tx)
    .await?;
    queue_removal(&mut tx, environment, left, false, Reason::Moved).await?;
    let hosts = hosts_of(&mut tx, environment).await?;
    audit_env(
        &mut tx,
        actor,
        "environment.move.cancel",
        json!({
            "project_id": env.project_id,
            "environment_id": environment,
            "environment": env.name,
            "server_id": back,
            "abandoned": left,
        }),
    )
    .await?;
    tx.commit().await?;
    if let Err(e) = send_removals(state, left).await {
        tracing::error!(error = %e, server = %left, "retraits d'environnement non envoyes : renvoyes a la reconnexion");
    }
    domains::push_routes(state).await;
    remove_certificates_on(state, left, &hosts);
    Ok(())
}

/// Supprime l'environnement (jamais production : [`EnvError::Production`] ;
/// [`EnvError::Busy`] pendant un deploiement) : retrait inscrit pour
/// chaque serveur non revoque ou il a tourne, ou il est place, qu'il quitte
/// ou ou il a laisse des volumes ; puis la ligne est supprimee (domaines,
/// services, variables, deploiements en cascade ; ses deploy hooks sont
/// supprimes explicitement et nommes dans l'audit). Les retraits partent
/// apres la validation et repartent a chaque reconnexion jusqu'a l'accuse.
/// Audit `environment.delete`.
pub async fn delete(
    state: &AppState,
    environment: Uuid,
    purge_volumes: bool,
    actor: Uuid,
) -> Result<(), EnvError> {
    let mut tx = state.db.begin().await?;
    let env = lock(&mut tx, environment).await?;
    validate(state, &mut tx, &env, Op::Delete).await?;
    let servers: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT x.s FROM ( \
             SELECT server_id AS s FROM deployments \
              WHERE environment_id = $1 AND server_id IS NOT NULL AND {DISPATCHED} \
             UNION SELECT server_id FROM environments WHERE id = $1 AND server_id IS NOT NULL \
             UNION SELECT moving_from FROM environments WHERE id = $1 AND moving_from IS NOT NULL \
             UNION SELECT server_id FROM environment_leftovers \
                    WHERE environment_id = $1 AND purged_at IS NULL \
             UNION SELECT server_id FROM environment_removals WHERE environment_id = $1) x \
         JOIN servers v ON v.id = x.s WHERE v.revoked_at IS NULL ORDER BY x.s"
    )))
    .bind(environment)
    .fetch_all(&mut *tx)
    .await?;
    for server in &servers {
        queue_removal(
            &mut tx,
            environment,
            *server,
            purge_volumes,
            Reason::Deleted,
        )
        .await?;
    }
    let hosts = hosts_of(&mut tx, environment).await?;
    // Bases liees, relevees avant la cascade qui emporte le lien : leur
    // etat voulu, sans lien, part apres la validation (C1, D9).
    let linked = databases::ops::linked_to(&mut tx, &[environment]).await?;
    // Deploy hooks de l'environnement : supprimes avec lui (la cle etrangere
    // le ferait en cascade), mais explicitement, pour que l'audit les nomme
    // (identifiant et nom, jamais le secret ; revue P13a, I4).
    let hooks: Vec<(Uuid, String)> =
        sqlx::query_as("DELETE FROM deploy_hooks WHERE environment_id = $1 RETURNING id, name")
            .bind(environment)
            .fetch_all(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM environments WHERE id = $1")
        .bind(environment)
        .execute(&mut *tx)
        .await?;
    let hooks: Vec<serde_json::Value> = hooks
        .into_iter()
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect();
    audit_env(
        &mut tx,
        actor,
        "environment.delete",
        json!({
            "project_id": env.project_id,
            "environment_id": environment,
            "environment": env.name,
            "purge_volumes": purge_volumes,
            "servers": servers,
            "deploy_hooks": hooks,
            "databases": linked,
        }),
    )
    .await?;
    tx.commit().await?;
    databases::ops::push_unlinked(state, &linked).await;
    for server in &servers {
        if let Err(e) = send_removals(state, *server).await {
            tracing::error!(error = %e, %server, "retraits d'environnement non envoyes : renvoyes a la reconnexion");
        }
    }
    domains::push_routes(state).await;
    domains::remove_certificates(state, &hosts);
    state.logs.invalidate(env.project_id);
    Ok(())
}

/// Inscrit le retrait de l'environnement de `server` (rien pour un serveur
/// revoque : il ne se reconnecte jamais), dans la transaction du geste.
/// L'ordre porte les deploiements de l'environnement faits sur ce serveur
/// et pas encore nettoyes (precision P05 : seulement ceux-la, les plus
/// recents d'abord, [`proto::MAX_REMOVE_DEPLOYMENTS`] au plus), figes ici :
/// un environnement supprime perd ses deploiements en cascade. Une demande
/// repetee fusionne avec la precedente (purge si l'une la demande) ; la
/// liste fusionnee garde d'abord la nouvelle (les plus recents), puis
/// l'ancienne, sans doublon ni deploiement nettoye entre-temps, dans cet
/// ordre jusqu'au plafond (revue P08, m5).
///
/// Une ligne n'est fusionnee qu'une fois avant son accuse, d'ou un simple
/// drapeau `merged` plutot qu'un compteur de generation (revue P08) : une
/// demande de retrait sur un serveur ne nait que d'un depart (fin de
/// deplacement pour l'ancien serveur, annulation pour le nouveau) ou de la
/// suppression ; revenir sur ce serveur est refuse tant que le retrait
/// attend son accuse ([`EnvError::RemovalPending`]), donc aucun second
/// depart n'y est possible, et la suppression est le dernier geste sur
/// l'environnement. La seule fusion possible est donc un depart suivi de la
/// suppression. Si un nouveau geste rendait deux fusions possibles, passer
/// `merged` a un compteur.
///
/// Sans purge, si l'environnement a tourne sur ce serveur, ses volumes y
/// restent : ligne `environment_leftovers` (re)ouverte (`purged_at` remis
/// a vide, precision P01).
async fn queue_removal(
    conn: &mut PgConnection,
    environment: Uuid,
    server: Uuid,
    purge_volumes: bool,
    reason: Reason,
) -> sqlx::Result<()> {
    let active: Option<bool> =
        sqlx::query_scalar("SELECT revoked_at IS NULL FROM servers WHERE id = $1")
            .bind(server)
            .fetch_optional(&mut *conn)
            .await?;
    if active != Some(true) {
        return Ok(());
    }
    let max = i64::try_from(proto::MAX_REMOVE_DEPLOYMENTS).unwrap_or(i64::MAX);
    let deployments: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM deployments \
         WHERE environment_id = $1 AND server_id = $2 AND cleaned_at IS NULL AND {DISPATCHED} \
         ORDER BY created_at DESC, number DESC LIMIT $3"
    )))
    .bind(environment)
    .bind(server)
    .bind(max)
    .fetch_all(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO environment_removals (environment_id, project_id, server_id, purge_volumes, \
                                           reason, deployments, environment_name) \
         SELECT e.id, e.project_id, $2, $3, $4, $5, e.name FROM environments e WHERE e.id = $1 \
         ON CONFLICT (environment_id, server_id) DO UPDATE SET \
             purge_volumes = environment_removals.purge_volumes OR EXCLUDED.purge_volumes, \
             merged = true, \
             reason = EXCLUDED.reason, \
             environment_name = EXCLUDED.environment_name, \
             requested_at = now(), \
             deployments = ARRAY(SELECT u.d \
                 FROM unnest(EXCLUDED.deployments || environment_removals.deployments) \
                      WITH ORDINALITY AS u(d, n) \
                 WHERE NOT EXISTS (SELECT 1 FROM deployments c \
                                   WHERE c.id = u.d AND c.cleaned_at IS NOT NULL) \
                 GROUP BY u.d ORDER BY min(u.n) LIMIT $6)",
    )
    .bind(environment)
    .bind(server)
    .bind(purge_volumes)
    .bind(reason.as_str())
    .bind(&deployments)
    .bind(max)
    .execute(&mut *conn)
    .await?;
    if !purge_volumes {
        let ran: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM deployments \
             WHERE environment_id = $1 AND server_id = $2 AND {DISPATCHED})"
        )))
        .bind(environment)
        .bind(server)
        .fetch_one(&mut *conn)
        .await?;
        if ran {
            sqlx::query(
                "INSERT INTO environment_leftovers (environment_id, project_id, environment_name, \
                                                    server_id, reason, left_at, purged_at) \
                 SELECT e.id, e.project_id, e.name, $2, $3, now(), NULL \
                 FROM environments e WHERE e.id = $1 \
                 ON CONFLICT (environment_id, server_id) DO UPDATE SET \
                     project_id = EXCLUDED.project_id, \
                     environment_name = EXCLUDED.environment_name, \
                     reason = EXCLUDED.reason, \
                     left_at = EXCLUDED.left_at, \
                     purged_at = NULL",
            )
            .bind(environment)
            .bind(server)
            .bind(reason.as_str())
            .execute(&mut *conn)
            .await?;
        }
    }
    Ok(())
}

/// Ligne `environment_removals` a envoyer.
#[derive(sqlx::FromRow)]
struct Removal {
    environment_id: Uuid,
    project_id: Uuid,
    purge_volumes: bool,
    deployments: Vec<Uuid>,
    environment_name: Option<String>,
    reason: String,
}

/// Colonnes d'une [`Removal`] (table `environment_removals` d'alias `r`).
/// Les deploiements nettoyes depuis la demande (retires entre-temps, par
/// exemple par la retention) sortent de la liste envoyee, dans l'ordre de
/// la ligne (revue P08, m5) ; ceux qui n'existent plus en base (environnement
/// supprime, deploiements partis en cascade) y restent : leurs conteneurs
/// sont peut-etre encore sur le serveur.
const REMOVAL_COLUMNS: &str = "r.environment_id, r.project_id, r.purge_volumes, \
     ARRAY(SELECT u.d FROM unnest(r.deployments) WITH ORDINALITY AS u(d, n) \
           WHERE NOT EXISTS (SELECT 1 FROM deployments c \
                             WHERE c.id = u.d AND c.cleaned_at IS NOT NULL) \
           ORDER BY u.n) AS deployments, \
     r.environment_name, r.reason";

/// Envoie a `server` les retraits d'environnement qu'il n'a pas encore
/// confirmes (apres un geste, et a chaque reconnexion par `reconcile`).
/// Agent v8 : `RemoveEnvironment`, la ligne attend l'accuse ([`removed`]).
/// Agent v6/v7 (`RemoveEnvironment` inconnu) : repli sur un
/// `RemoveDeployment` par deploiement liste ; une fois tous partis, la ligne
/// est close et les volumes, que ces agents ne savent pas retirer, sont
/// signales (`environment_leftovers`), meme si la purge etait demandee.
/// Agent absent ou file pleine : renvoye a la reconnexion.
pub async fn send_removals(state: &AppState, server: Uuid) -> sqlx::Result<()> {
    // Requete fixe : `REMOVAL_COLUMNS` est une constante du code.
    let rows: Vec<Removal> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {REMOVAL_COLUMNS} FROM environment_removals r \
         WHERE r.server_id = $1 ORDER BY r.requested_at, r.environment_id"
    )))
    .bind(server)
    .fetch_all(&state.db)
    .await?;
    send_rows(state, server, rows).await
}

/// Renvoie a `server` le retrait de `environment` seul (voir [`removed`]).
async fn send_removal(state: &AppState, server: Uuid, environment: Uuid) -> sqlx::Result<()> {
    let rows: Vec<Removal> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {REMOVAL_COLUMNS} FROM environment_removals r \
         WHERE r.server_id = $1 AND r.environment_id = $2"
    )))
    .bind(server)
    .bind(environment)
    .fetch_all(&state.db)
    .await?;
    send_rows(state, server, rows).await
}

async fn send_rows(state: &AppState, server: Uuid, rows: Vec<Removal>) -> sqlx::Result<()> {
    for row in rows {
        let order = ControlToAgent::RemoveEnvironment {
            project_id: ProjectId(row.project_id),
            environment_id: EnvironmentId(row.environment_id),
            purge_volumes: row.purge_volumes,
            deployments: row.deployments.iter().copied().map(DeploymentId).collect(),
        };
        match state.agents.send(ServerId(server), order) {
            Ok(()) => {}
            Err(SendError::Unsupported) => legacy_removal(state, server, &row).await?,
            Err(e) => {
                tracing::warn!(%server, environment = %row.environment_id,
                    "retrait d'environnement non envoye : {e}");
            }
        }
    }
    Ok(())
}

/// Repli d'un agent v6/v7 : voir [`send_removals`].
async fn legacy_removal(state: &AppState, server: Uuid, row: &Removal) -> sqlx::Result<()> {
    for id in &row.deployments {
        let order = ControlToAgent::RemoveDeployment {
            deployment_id: DeploymentId(*id),
        };
        if let Err(e) = state.agents.send(ServerId(server), order) {
            tracing::warn!(%server, deployment = %id, "retrait differe : {e}");
            return Ok(());
        }
    }
    let mut tx = state.db.begin().await?;
    sqlx::query(
        "UPDATE deployments \
         SET removal_requested_at = COALESCE(removal_requested_at, to_timestamp($2::float8)) \
         WHERE id = ANY($1)",
    )
    .bind(&row.deployments)
    .bind(orchestrator::now(state))
    .execute(&mut *tx)
    .await?;
    let ran: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM deployments \
         WHERE environment_id = $1 AND server_id = $2 AND {DISPATCHED})"
    )))
    .bind(row.environment_id)
    .bind(server)
    .fetch_one(&mut *tx)
    .await?;
    if ran || !row.deployments.is_empty() {
        // Projet supprime : plus rien a signaler (ses volumes restants
        // relevent de `RemoveProject`).
        sqlx::query(
            "INSERT INTO environment_leftovers (environment_id, project_id, environment_name, \
                                                server_id, reason, left_at, purged_at) \
             SELECT $1, p.id, n.name, $4, $5, now(), NULL \
             FROM projects p \
             CROSS JOIN (SELECT COALESCE($3, (SELECT name FROM environments WHERE id = $1)) AS name) n \
             WHERE p.id = $2 AND n.name IS NOT NULL \
             ON CONFLICT (environment_id, server_id) DO UPDATE SET \
                 environment_name = EXCLUDED.environment_name, \
                 reason = EXCLUDED.reason, \
                 left_at = EXCLUDED.left_at, \
                 purged_at = NULL",
        )
        .bind(row.environment_id)
        .bind(row.project_id)
        .bind(row.environment_name.as_deref())
        .bind(server)
        .bind(&row.reason)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("DELETE FROM environment_removals WHERE environment_id = $1 AND server_id = $2")
        .bind(row.environment_id)
        .bind(server)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::warn!(%server, environment = %row.environment_id,
        "agent sans RemoveEnvironment : deploiements retires, volumes laisses sur le serveur");
    Ok(())
}

/// Accuse `EnvironmentRemoved` de `server` : la ligne de retrait disparait
/// (purge faite : volumes notes effaces), et les deploiements termines de
/// l'environnement sur ce serveur sont nettoyes. Un accuse sans retrait en
/// attente (autre serveur, accuse rejoue) est ignore.
///
/// L'accuse ne dit pas a quel ordre il repond : si la ligne a ete fusionnee
/// avec une nouvelle demande (`merged`, par exemple une purge ajoutee
/// apres un premier envoi sans purge), il peut repondre a l'ordre d'avant.
/// La ligne reste alors ouverte, sans rien noter, et l'ordre fusionne est
/// renvoye : seul l'accuse suivant la ferme.
pub async fn removed(state: &AppState, server: Uuid, environment: Uuid) -> sqlx::Result<()> {
    let mut tx = state.db.begin().await?;
    let merged: Option<bool> = sqlx::query_scalar(
        "SELECT merged FROM environment_removals \
         WHERE environment_id = $1 AND server_id = $2 FOR UPDATE",
    )
    .bind(environment)
    .bind(server)
    .fetch_optional(&mut *tx)
    .await?;
    match merged {
        None => return Ok(()),
        Some(true) => {
            sqlx::query(
                "UPDATE environment_removals SET merged = false \
                 WHERE environment_id = $1 AND server_id = $2",
            )
            .bind(environment)
            .bind(server)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return send_removal(state, server, environment).await;
        }
        Some(false) => {}
    }
    let purge: bool = sqlx::query_scalar(
        "DELETE FROM environment_removals WHERE environment_id = $1 AND server_id = $2 \
         RETURNING purge_volumes",
    )
    .bind(environment)
    .bind(server)
    .fetch_one(&mut *tx)
    .await?;
    if purge {
        sqlx::query(
            "UPDATE environment_leftovers SET purged_at = GREATEST(now(), left_at) \
             WHERE environment_id = $1 AND server_id = $2 AND purged_at IS NULL",
        )
        .bind(environment)
        .bind(server)
        .execute(&mut *tx)
        .await?;
    }
    let done: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM deployments WHERE environment_id = $1 AND server_id = $2 \
         AND cleaned_at IS NULL AND status IN ('success', 'failed', 'cancelled') FOR UPDATE",
    )
    .bind(environment)
    .bind(server)
    .fetch_all(&mut *tx)
    .await?;
    for id in done {
        retention::mark_cleaned(&mut tx, state, id).await?;
    }
    tx.commit().await
}

/// Environnement place sur un serveur, ou qui le quitte.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Hosted {
    pub project_id: Uuid,
    pub project: String,
    pub environment: String,
    /// En partance : deplacement en cours depuis ce serveur.
    pub moving: bool,
}

/// Environnements places sur `server` (ligne sans serveur : sur le serveur
/// local) ou qui le quittent (deplacement en cours), par projet puis par
/// nom. Tant qu'il en reste, le serveur ne se revoque pas.
pub async fn hosted(conn: &mut PgConnection, server: Uuid) -> sqlx::Result<Vec<Hosted>> {
    // Requete fixe : `SERVER_OR_LOCAL` est une constante.
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.id AS project_id, p.name AS project, e.name AS environment, \
                COALESCE(e.moving_from = $1, false) AS moving \
         FROM environments e JOIN projects p ON p.id = e.project_id \
         WHERE {SERVER_OR_LOCAL} = $1 OR e.moving_from = $1 \
         ORDER BY p.name, e.name"
    )))
    .bind(server)
    .fetch_all(conn)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`served`] reprend [`SERVER_OR_LOCAL`] en renommant son alias : le
    /// renommage doit toucher l'unique reference a l'environnement.
    #[test]
    fn served_reuses_server_or_local() {
        assert_eq!(SERVER_OR_LOCAL.matches("e.server_id").count(), 1);
        let sql = served("$1");
        assert!(sql.contains("COALESCE(sv_e.server_id,"), "{sql}");
        assert!(!sql.contains(" e."), "{sql}");
        assert!(!sql.contains("(e."), "{sql}");
    }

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
