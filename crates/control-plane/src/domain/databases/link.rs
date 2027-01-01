//! Lien d'une base a un environnement et variable geree (v0.2, tranche 3,
//! tache 12).
//!
//! - Une base est reliee a **un seul** environnement d'un projet, sur le
//!   meme serveur (D2) ; un environnement recoit au plus [`MAX_LINKS`] bases
//!   (le plafond de `DeploySpec.database_networks`).
//! - L'URL de connexion du compte application est une variable **secrete
//!   geree** de l'environnement (`project_variables.database_id`) : scellee
//!   comme les autres secrets (`variables::Owner::Project`), masquee dans les
//!   journaux, envoyee au deploiement par `variables::resolve_env`, jamais
//!   modifiable ni supprimable a la main tant que le lien existe.
//! - Ordre des verrous, toujours le meme (revue Q09, M6) : la ligne de la
//!   base (`FOR UPDATE`), puis le verrou consultatif de deploiement de
//!   l'environnement, puis sa ligne (`FOR UPDATE`), puis le verrou des
//!   plafonds du projet (`variables::check_caps`). `ops::on_op_result` et
//!   `ops::delete` prennent aussi la base avant l'environnement.
//!
//! Aucune valeur ne sort d'ici : ni dans un journal, ni dans une erreur, ni
//! dans l'audit (ecrit par l'appelant, sans valeur).

use shared::databases::{Account, connection_url, host};
use shared::ids::DatabaseId;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{Database, DbError, DbState, readiness, store};
use crate::domain::deployments;
use crate::domain::environments;
use crate::domain::variables::{self, Owner, VarError};
use crate::secrets::{SecretBox, labels};

/// Bases reliees au plus a un environnement (`proto::MAX_DATABASE_NETWORKS`).
pub const MAX_LINKS: usize = proto::MAX_DATABASE_NETWORKS;

/// Environnement relie par [`link`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linked {
    pub project_id: Uuid,
    pub environment: String,
    pub variable: String,
    /// Une variable non geree du meme nom a ete remplacee (`replace`).
    pub replaced: bool,
    /// Faux si le meme lien existait deja (rien n'a change).
    pub changed: bool,
}

/// Lien retire par [`unlink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unlinked {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub environment: String,
    pub variable: String,
}

/// Verrous de l'environnement apres celui de la base : consultatif de
/// deploiement, puis la ligne (les ecritures de variables la prennent
/// aussi, et un deploiement la lit `FOR SHARE` avant de resoudre ses
/// variables).
async fn lock_environment(conn: &mut PgConnection, environment: Uuid) -> sqlx::Result<()> {
    deployments::lock_environment(conn, environment).await?;
    variables::lock_environment(conn, environment).await
}

/// URL de connexion du compte application de `db`, scellee pour la ligne
/// `(environment, variable)` de `project_variables`. Le clair ne vit que
/// dans des `Zeroizing`.
fn sealed_url(
    secrets: &SecretBox,
    db: &Database,
    app_sealed: &[u8],
    environment: Uuid,
    variable: &str,
) -> Result<Vec<u8>, DbError> {
    let password = store::open(
        secrets,
        &labels::database_password(db.id, Account::App),
        app_sealed,
    )?;
    let url = connection_url(db.engine, &db.name, &password, &host(&db.name));
    Owner::Project {
        environment,
        key: variable,
    }
    .seal(secrets, url.as_bytes())
    .map_err(|_| DbError::Seal)
}

fn caps_error(e: VarError) -> DbError {
    match e {
        VarError::Invalid(_) | VarError::Overlap => DbError::VariablesTooLarge,
        VarError::Db(e) => DbError::Db(e),
        VarError::NotFound | VarError::Managed | VarError::Seal => DbError::Seal,
    }
}

/// Relie la base `id` a `environment` sous la variable `variable` (defaut :
/// celle du moteur, `DATABASE_URL` ou `REDIS_URL`), dans la
/// transaction de l'appelant (audit `database.link` par l'appelant, puis
/// `ops::push` apres le commit : l'agent rattache alors l'environnement).
///
/// Refus, avant toute ecriture : base introuvable, operation en attente
/// (D15), base deja reliee ailleurs ([`DbError::AlreadyLinked`] ; le meme
/// lien rend `changed: false`), nom de variable invalide, environnement
/// introuvable, en deplacement, sur un autre serveur, deja relie a
/// [`MAX_LINKS`] bases, variable geree par une autre base, variable non
/// geree du meme nom sans `replace` (point de revue 5). Ensuite : variable
/// secrete geree ecrite, lien inscrit, plafonds verifies
/// (`variables::check_caps`), environnement « a appliquer ».
#[allow(clippy::too_many_arguments)]
pub async fn link(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    id: Uuid,
    environment: Uuid,
    variable: Option<&str>,
    replace: bool,
    actor: Uuid,
    now: f64,
) -> Result<Linked, DbError> {
    let db = store::lock(conn, id).await?.ok_or(DbError::NotFound)?;
    store::ensure_no_pending_op(conn, id).await?;
    // Nom par defaut : celui du moteur (D2).
    let variable = variable.unwrap_or(db.engine.default_variable());
    if let Some(current) = &db.link {
        if current.environment_id == environment && current.variable == variable {
            return Ok(Linked {
                project_id: current.project_id,
                environment: current.environment.clone(),
                variable: current.variable.clone(),
                replaced: false,
                changed: false,
            });
        }
        return Err(DbError::AlreadyLinked);
    }
    if !variables::valid_key(variable) {
        return Err(DbError::InvalidVariable);
    }

    lock_environment(conn, environment).await?;
    let env: Option<(Uuid, String, Option<Uuid>)> =
        sqlx::query_as("SELECT project_id, name, moving_from FROM environments WHERE id = $1")
            .bind(environment)
            .fetch_optional(&mut *conn)
            .await?;
    let (project, env_name, moving_from) = env.ok_or(DbError::EnvironmentNotFound)?;
    if moving_from.is_some() {
        return Err(DbError::MoveInProgress);
    }
    let server = environments::placed_server(conn, environment).await?;
    if server != Some(db.server_id) {
        return Err(DbError::OtherServer);
    }
    let links: i64 =
        sqlx::query_scalar("SELECT count(*) FROM database_links WHERE environment_id = $1")
            .bind(environment)
            .fetch_one(&mut *conn)
            .await?;
    if usize::try_from(links).unwrap_or(usize::MAX) >= MAX_LINKS {
        return Err(DbError::TooManyLinks);
    }
    let existing: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT database_id FROM project_variables WHERE environment_id = $1 AND key = $2",
    )
    .bind(environment)
    .bind(variable)
    .fetch_optional(&mut *conn)
    .await?;
    let replaced = match existing {
        None => false,
        Some(Some(_)) => return Err(DbError::VariableManaged),
        Some(None) if !replace => return Err(DbError::VariableExists),
        Some(None) => {
            sqlx::query(
                "DELETE FROM project_variables \
                 WHERE environment_id = $1 AND key = $2 AND database_id IS NULL",
            )
            .bind(environment)
            .bind(variable)
            .execute(&mut *conn)
            .await?;
            true
        }
    };

    let app_sealed = store::app_password_sealed(conn, id)
        .await?
        .ok_or(DbError::NotFound)?;
    let sealed = sealed_url(secrets, &db, &app_sealed, environment, variable)?;
    sqlx::query(
        "INSERT INTO project_variables \
           (id, environment_id, key, secret, value, value_sealed, updated_by, updated_at, \
            database_id) \
         VALUES ($1, $2, $3, true, NULL, $4, $5, to_timestamp($6::float8), $7)",
    )
    .bind(Uuid::new_v4())
    .bind(environment)
    .bind(variable)
    .bind(sealed)
    .bind(actor)
    .bind(now)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO database_links (database_id, environment_id, variable) VALUES ($1, $2, $3)",
    )
    .bind(id)
    .bind(environment)
    .bind(variable)
    .execute(&mut *conn)
    .await?;
    variables::check_caps(conn, secrets, project, &[(environment, env_name.clone())])
        .await
        .map_err(caps_error)?;
    variables::touch(conn, environment, now).await?;
    Ok(Linked {
        project_id: project,
        environment: env_name,
        variable: variable.to_owned(),
        replaced,
        changed: true,
    })
}

/// Delie la base `id`, dans la transaction de l'appelant : variable geree
/// supprimee, lien retire, environnement « a appliquer ». Apres le commit,
/// `ops::push` envoie l'etat voulu sans lien (l'agent detache aussitot,
/// D9). Refuse pendant une operation (D15). Sans lien : `None`, rien ne
/// change.
pub async fn unlink(
    conn: &mut PgConnection,
    id: Uuid,
    now: f64,
) -> Result<Option<Unlinked>, DbError> {
    let db = store::lock(conn, id).await?.ok_or(DbError::NotFound)?;
    store::ensure_no_pending_op(conn, id).await?;
    let Some(current) = db.link else {
        return Ok(None);
    };
    lock_environment(conn, current.environment_id).await?;
    sqlx::query("DELETE FROM project_variables WHERE environment_id = $1 AND database_id = $2")
        .bind(current.environment_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM database_links WHERE database_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    variables::touch(conn, current.environment_id, now).await?;
    // Un deploiement qui attendait la base part sans elle, tout de suite
    // (tache 13) : sous le verrou de l'environnement, donc jamais entre sa
    // lecture des liens et sa decision.
    if db.state == DbState::Creating {
        readiness::wake(conn, current.environment_id).await?;
    }
    Ok(Some(Unlinked {
        project_id: current.project_id,
        environment_id: current.environment_id,
        environment: current.environment,
        variable: current.variable,
    }))
}

/// Reecrit la variable geree de l'environnement lie avec le mot de passe
/// application **actuel** de la base (apres une rotation adoptee, ou quand
/// l'adresse de la base change), dans la transaction de l'appelant, qui
/// tient deja la ligne de la base. Sans lien : ne fait rien ; rend le
/// projet lie sinon (masquage de ses journaux a relire apres le commit).
///
/// Les plafonds ne sont pas reverifies : l'URL d'une base garde la meme
/// longueur (mot de passe de longueur fixe), et un refus ici bloquerait la
/// rotation pour toujours.
pub async fn rewrite_variable(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    id: Uuid,
    actor: Option<Uuid>,
    now: f64,
) -> Result<Option<Uuid>, DbError> {
    let db = store::lock(conn, id).await?.ok_or(DbError::NotFound)?;
    let Some(current) = db.link.clone() else {
        return Ok(None);
    };
    lock_environment(conn, current.environment_id).await?;
    let app_sealed = store::app_password_sealed(conn, id)
        .await?
        .ok_or(DbError::NotFound)?;
    let sealed = sealed_url(
        secrets,
        &db,
        &app_sealed,
        current.environment_id,
        &current.variable,
    )?;
    // Ligne geree absente (incoherence) : recreee. Une variable non geree du
    // meme nom n'est jamais ecrasee (refusee au lien, point de revue 5).
    let written = sqlx::query(
        "INSERT INTO project_variables \
           (id, environment_id, key, secret, value, value_sealed, updated_by, updated_at, \
            database_id) \
         VALUES ($1, $2, $3, true, NULL, $4, $5, to_timestamp($6::float8), $7) \
         ON CONFLICT (environment_id, key) DO UPDATE SET \
           value_sealed = EXCLUDED.value_sealed, updated_by = EXCLUDED.updated_by, \
           updated_at = EXCLUDED.updated_at \
         WHERE project_variables.database_id = EXCLUDED.database_id",
    )
    .bind(Uuid::new_v4())
    .bind(current.environment_id)
    .bind(&current.variable)
    .bind(sealed)
    .bind(actor)
    .bind(now)
    .bind(id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if written != 1 {
        // Variable non geree du meme nom a sa place (incoherence) : rien
        // n'est ecrase. Identifiants seulement, jamais de valeur.
        tracing::error!(
            database = %id,
            environment = %current.environment_id,
            "variable geree de la base non reecrite"
        );
    }
    variables::touch(conn, current.environment_id, now).await?;
    Ok(Some(current.project_id))
}

/// Reseaux des bases reliees a `environment`, sans doublon, dans un ordre
/// stable (`DeploySpec.database_networks`). Lecture simple, sans verrou sur
/// `databases` (revue Q09, M6).
pub async fn database_networks(
    conn: &mut PgConnection,
    environment: Uuid,
) -> sqlx::Result<Vec<DatabaseId>> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT database_id FROM database_links WHERE environment_id = $1 \
         ORDER BY database_id",
    )
    .bind(environment)
    .fetch_all(conn)
    .await?;
    Ok(ids.into_iter().map(DatabaseId).collect())
}
