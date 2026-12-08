//! Arguments de build secrets confirmes (Compose C6) : un argument de
//! `build.args` dont la valeur vient d'une variable secrete n'est passe a
//! BuildKit que si l'utilisateur a accepte de le figer dans l'image (case
//! « Figer cette valeur secrete dans l'image »), par environnement et par nom
//! d'argument. Table `build_arg_confirmations` : qui, quand ; aucune valeur.

use api_types::variables::BuildArgConfirmation;
use shared::compose_rules::{MAX_BUILD_ARGS, reserved_build_arg, valid_build_arg_name};
use sqlx::PgConnection;
use uuid::Uuid;

/// Confirmations au plus par environnement (autant que d'arguments par
/// service).
pub const MAX_CONFIRMATIONS: usize = MAX_BUILD_ARGS;

const TS: &str = "'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'";

/// Nom d'argument confirmable, sinon le message (422).
pub fn check_name(arg: &str) -> Result<(), String> {
    if !valid_build_arg_name(arg) {
        return Err(format!(
            "Argument de build {} invalide : lettres, chiffres et _ (sans chiffre en tête), 128 caractères au plus.",
            shown(arg)
        ));
    }
    if let Some(why) = reserved_build_arg(arg) {
        return Err(format!("Argument de build {arg} réservé : {why}."));
    }
    Ok(())
}

/// Nom affichable dans un message : tronque, caracteres de controle retires.
fn shown(arg: &str) -> String {
    arg.chars().filter(|c| !c.is_control()).take(64).collect()
}

/// Confirmations de l'environnement, par nom.
pub async fn list(
    conn: &mut PgConnection,
    environment: Uuid,
) -> sqlx::Result<Vec<BuildArgConfirmation>> {
    // Texte constant (format de date) : aucune donnee dans la requete.
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT c.arg, to_char(c.confirmed_at AT TIME ZONE 'UTC', {TS}), u.name \
         FROM build_arg_confirmations c LEFT JOIN users u ON u.id = c.confirmed_by \
         WHERE c.environment_id = $1 ORDER BY c.arg"
    )))
    .bind(environment)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(arg, confirmed_at, confirmed_by)| BuildArgConfirmation {
            arg,
            confirmed_at,
            confirmed_by,
        })
        .collect())
}

/// Noms confirmes de l'environnement (ordre des noms).
pub async fn confirmed(conn: &mut PgConnection, environment: Uuid) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT arg FROM build_arg_confirmations WHERE environment_id = $1 ORDER BY arg",
    )
    .bind(environment)
    .fetch_all(conn)
    .await
}

/// Resultat d'une confirmation.
#[derive(Debug, PartialEq, Eq)]
pub enum Confirmed {
    /// Nouvelle confirmation.
    Added,
    /// Deja confirme (qui et quand inchanges).
    Already,
    /// [`MAX_CONFIRMATIONS`] atteint.
    Full,
}

/// Confirme `arg` (nom deja verifie par [`check_name`]). L'environnement doit
/// etre verrouille par l'appelant (plafond exact).
pub async fn confirm(
    conn: &mut PgConnection,
    environment: Uuid,
    arg: &str,
    actor: Uuid,
    now: f64,
) -> sqlx::Result<Confirmed> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM build_arg_confirmations WHERE environment_id = $1",
    )
    .bind(environment)
    .fetch_one(&mut *conn)
    .await?;
    let inserted = sqlx::query(
        "INSERT INTO build_arg_confirmations (environment_id, arg, confirmed_by, confirmed_at) \
         SELECT $1, $2, $3, to_timestamp($4::float8) WHERE $5 \
         ON CONFLICT (environment_id, arg) DO NOTHING",
    )
    .bind(environment)
    .bind(arg)
    .bind(actor)
    .bind(now)
    .bind(count < MAX_CONFIRMATIONS as i64)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if inserted > 0 {
        return Ok(Confirmed::Added);
    }
    let exists: Option<bool> = sqlx::query_scalar(
        "SELECT true FROM build_arg_confirmations WHERE environment_id = $1 AND arg = $2",
    )
    .bind(environment)
    .bind(arg)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(if exists.is_some() {
        Confirmed::Already
    } else {
        Confirmed::Full
    })
}

/// Retire la confirmation ; faux si elle n'existait pas.
pub async fn revoke(conn: &mut PgConnection, environment: Uuid, arg: &str) -> sqlx::Result<bool> {
    let n =
        sqlx::query("DELETE FROM build_arg_confirmations WHERE environment_id = $1 AND arg = $2")
            .bind(environment)
            .bind(arg)
            .execute(conn)
            .await?
            .rows_affected();
    Ok(n > 0)
}
