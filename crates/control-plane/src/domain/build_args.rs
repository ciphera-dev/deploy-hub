//! Arguments de build secrets confirmes (Compose C6) : un argument de
//! `build.args` dont la valeur vient d'une variable secrete n'est passe a
//! BuildKit que si l'utilisateur a accepte de le figer dans l'image (case
//! « Figer cette valeur secrete dans l'image »), par environnement, nom
//! d'argument et variable secrete source. Seules les variables secretes
//! citees par une confirmation sont transmises a l'agent. Table
//! `build_arg_confirmations` : qui, quand ; aucune valeur.

use api_types::variables::BuildArgConfirmation;
use proto::messages::ConfirmedArg;
use shared::compose_rules::{MAX_BUILD_ARGS, reserved_build_arg, valid_build_arg_name};
use sqlx::PgConnection;
use uuid::Uuid;

use super::variables::valid_key;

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

/// Nom de variable source valide (comme une variable du projet), sinon le
/// message (422).
pub fn check_variable(variable: &str) -> Result<(), String> {
    if valid_key(variable) {
        Ok(())
    } else {
        Err(format!(
            "Variable {} invalide : majuscules, chiffres et _ (sans chiffre en tête), 128 caractères au plus.",
            shown(variable)
        ))
    }
}

/// Nom affichable dans un message : tronque, caracteres de controle retires.
fn shown(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(64).collect()
}

/// Vrai si le projet se construit avec Compose (seul cas ou une
/// confirmation sert).
pub async fn is_compose(conn: &mut PgConnection, project: Uuid) -> sqlx::Result<bool> {
    let kind: Option<Option<String>> =
        sqlx::query_scalar("SELECT build_kind FROM projects WHERE id = $1")
            .bind(project)
            .fetch_optional(conn)
            .await?;
    Ok(kind.flatten().as_deref() == Some("compose"))
}

/// Confirmations de l'environnement, par argument puis variable.
pub async fn list(
    conn: &mut PgConnection,
    environment: Uuid,
) -> sqlx::Result<Vec<BuildArgConfirmation>> {
    // Texte constant (format de date) : aucune donnee dans la requete.
    let rows: Vec<(String, String, String, Option<String>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT c.arg, c.variable, to_char(c.confirmed_at AT TIME ZONE 'UTC', {TS}), u.name \
             FROM build_arg_confirmations c LEFT JOIN users u ON u.id = c.confirmed_by \
             WHERE c.environment_id = $1 ORDER BY c.arg, c.variable"
        )))
        .bind(environment)
        .fetch_all(conn)
        .await?;
    Ok(rows
        .into_iter()
        .map(
            |(arg, variable, confirmed_at, confirmed_by)| BuildArgConfirmation {
                arg,
                variable,
                confirmed_at,
                confirmed_by,
            },
        )
        .collect())
}

/// Couples confirmes de l'environnement (ordre des noms).
pub async fn confirmed(
    conn: &mut PgConnection,
    environment: Uuid,
) -> sqlx::Result<Vec<ConfirmedArg>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT arg, variable FROM build_arg_confirmations \
         WHERE environment_id = $1 ORDER BY arg, variable",
    )
    .bind(environment)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(arg, variable)| ConfirmedArg { arg, variable })
        .collect())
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

/// Confirme le couple (`arg`, `variable`), noms deja verifies par
/// [`check_name`] et [`check_variable`]. Correct seul, sans verrou de
/// l'appelant : la ligne de l'environnement est verrouillee ici (plafond
/// exact meme si deux confirmations arrivent ensemble), et l'insertion
/// s'appuie sur la cle primaire (`ON CONFLICT DO NOTHING`, jamais de
/// doublon).
pub async fn confirm(
    conn: &mut PgConnection,
    environment: Uuid,
    arg: &str,
    variable: &str,
    actor: Uuid,
    now: f64,
) -> sqlx::Result<Confirmed> {
    sqlx::query("SELECT 1 FROM environments WHERE id = $1 FOR UPDATE")
        .bind(environment)
        .execute(&mut *conn)
        .await?;
    let exists: Option<bool> = sqlx::query_scalar(
        "SELECT true FROM build_arg_confirmations \
         WHERE environment_id = $1 AND arg = $2 AND variable = $3",
    )
    .bind(environment)
    .bind(arg)
    .bind(variable)
    .fetch_optional(&mut *conn)
    .await?;
    if exists.is_some() {
        return Ok(Confirmed::Already);
    }
    let inserted = sqlx::query(
        "INSERT INTO build_arg_confirmations \
             (environment_id, arg, variable, confirmed_by, confirmed_at) \
         SELECT $1, $2, $3, $4, to_timestamp($5::float8) \
         WHERE (SELECT count(*) FROM build_arg_confirmations WHERE environment_id = $1) < $6 \
         ON CONFLICT (environment_id, arg, variable) DO NOTHING",
    )
    .bind(environment)
    .bind(arg)
    .bind(variable)
    .bind(actor)
    .bind(now)
    .bind(MAX_CONFIRMATIONS as i64)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(if inserted > 0 {
        Confirmed::Added
    } else {
        Confirmed::Full
    })
}

/// Retire la confirmation du couple ; faux si elle n'existait pas.
pub async fn revoke(
    conn: &mut PgConnection,
    environment: Uuid,
    arg: &str,
    variable: &str,
) -> sqlx::Result<bool> {
    let n = sqlx::query(
        "DELETE FROM build_arg_confirmations \
         WHERE environment_id = $1 AND arg = $2 AND variable = $3",
    )
    .bind(environment)
    .bind(arg)
    .bind(variable)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(n > 0)
}
