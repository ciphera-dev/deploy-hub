//! Un deploiement attend sa base (v0.2, tranche 3, tache 13 ; D11, D16,
//! point de revue 3).
//!
//! - Seule une base `creating` reliee a l'environnement fait attendre : le
//!   plus ancien deploiement en file y reste (`orchestrator::start_next`),
//!   et une reprise differee ([`schedule_recheck`], toutes les
//!   [`READY_RECHECK_SECS`] secondes) le reevalue, meme sans aucun rapport
//!   de l'agent. Une base `running` (ou `failed` apres avoir tourne, D16)
//!   n'ajoute aucun delai ; un environnement sans base non plus.
//! - Borne : [`READY_TIMEOUT_SECS`] apres la creation de la base, ou apres
//!   la mise en file du deploiement s'il est plus recent (base recreee par
//!   l'agent, qui repasse `creating`), le deploiement echoue avec
//!   [`not_ready`].
//! - Passage `creating` → `running` ou `failed` ([`settled`], appele par
//!   `ops::on_status` et par un echec pose par le plan de controle) :
//!   l'avancement de l'environnement lie repart tout de suite ; sur un
//!   echec, ses deploiements en file echouent d'abord avec [`not_started`].
//! - Delier ou supprimer une base qui se cree relance aussi l'avancement
//!   ([`wake`]) : le deploiement qui l'attendait part sans elle.
//!
//! Verrous (revue Q09, M6) : [`readiness`] lit `databases` sans verrou (sous
//! celui de l'environnement pris par l'appelant) ; [`settled`] est appele
//! sous le verrou de la ligne de la base et prend ensuite celui de
//! l'environnement. Aucun mot de passe n'est lu ici.

use jiff::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::domain::deployments::{self, DeployJob, orchestrator};
use crate::jobs::{self, JobKind, Schedule};
use crate::state::AppState;

/// Attente maximale d'une base `creating` par un deploiement (D11).
pub const READY_TIMEOUT_SECS: i64 = 600;
/// Intervalle des reprises differees d'un deploiement qui attend sa base.
pub const READY_RECHECK_SECS: i64 = 30;
const _: () = assert!(READY_RECHECK_SECS < READY_TIMEOUT_SECS);

/// Cause d'echec d'un deploiement dont la base n'a pas demarre.
pub fn not_started(name: &str, message: Option<&str>) -> String {
    let message = message
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or("cause inconnue");
    format!("La base {name} n'a pas démarré : {message}")
}

/// Cause d'echec d'un deploiement dont la base n'est pas prete a temps.
pub fn not_ready(name: &str) -> String {
    format!("La base {name} n'est pas prête après 10 minutes.")
}

/// Ce qu'attend le deploiement de `environment` mis en file a `queued_at`
/// avant de demarrer a `now` :
/// - `None` : rien n'attend (aucune base `creating` reliee) ;
/// - `Some(Ok(()))` : attendre ;
/// - `Some(Err(raison))` : echouer, la borne est depassee.
pub async fn readiness(
    conn: &mut PgConnection,
    environment: Uuid,
    queued_at: Timestamp,
    now: Timestamp,
) -> sqlx::Result<Option<Result<(), String>>> {
    let creating: Vec<(String, i64)> = sqlx::query_as(
        "SELECT d.name, (extract(epoch FROM d.created_at) * 1000000)::int8 \
         FROM database_links l JOIN databases d ON d.id = l.database_id \
         WHERE l.environment_id = $1 AND d.state = 'creating' \
         ORDER BY d.created_at, d.name",
    )
    .bind(environment)
    .fetch_all(conn)
    .await?;
    if creating.is_empty() {
        return Ok(None);
    }
    let timeout_us = READY_TIMEOUT_SECS * 1_000_000;
    for (name, created_us) in &creating {
        let since = (*created_us).max(queued_at.as_microsecond());
        if now.as_microsecond().saturating_sub(since) >= timeout_us {
            return Ok(Some(Err(not_ready(name))));
        }
    }
    Ok(Some(Ok(())))
}

fn advance_payload(environment: Uuid) -> sqlx::Result<serde_json::Value> {
    serde_json::to_value(DeployJob::Environment {
        environment_id: environment,
    })
    .map_err(|e| sqlx::Error::Encode(Box::new(e)))
}

/// Reprise differee de l'avancement de `environment`, a `now` +
/// [`READY_RECHECK_SECS`] (secondes Unix de l'horloge de l'application),
/// sauf si un avancement y attend deja en file : il reevaluera l'attente et
/// remettra sa propre reprise. Dans la transaction de l'appelant.
pub async fn schedule_recheck(
    conn: &mut PgConnection,
    environment: Uuid,
    now: f64,
) -> sqlx::Result<()> {
    let payload = advance_payload(environment)?;
    let queued: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM jobs WHERE kind = $1 AND status = 'queued' \
         AND payload = $2::jsonb)",
    )
    .bind(JobKind::Deploy.as_str())
    .bind(payload.to_string())
    .fetch_one(&mut *conn)
    .await?;
    if !queued {
        #[allow(clippy::cast_precision_loss)]
        let run_at = now + READY_RECHECK_SECS as f64;
        jobs::enqueue_with(
            conn,
            JobKind::Deploy,
            payload,
            None,
            Schedule {
                run_at: Some(run_at),
                max_attempts: None,
            },
        )
        .await?;
    }
    Ok(())
}

/// Relance tout de suite l'avancement de `environment` (une reprise
/// differee en file est avancee a maintenant). Dans la transaction de
/// l'appelant : la tache n'existe qu'au commit.
pub async fn wake(conn: &mut PgConnection, environment: Uuid) -> sqlx::Result<()> {
    jobs::enqueue_unless_queued(conn, JobKind::Deploy, advance_payload(environment)?).await?;
    Ok(())
}

/// La base `id` vient de quitter `creating` (ligne verrouillee par
/// l'appelant, dans sa transaction) : `failure` porte le message d'echec,
/// `None` pour une base prete. Sans lien : rien. Sinon, sous le verrou de
/// l'environnement lie, ses deploiements en file echouent sur un echec
/// ([`not_started`]), puis son avancement repart tout de suite.
pub async fn settled(
    conn: &mut PgConnection,
    state: &AppState,
    id: Uuid,
    failure: Option<&str>,
) -> sqlx::Result<()> {
    let linked: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT l.environment_id, d.name FROM database_links l \
         JOIN databases d ON d.id = l.database_id WHERE l.database_id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((environment, name)) = linked else {
        return Ok(());
    };
    deployments::lock_environment(conn, environment).await?;
    if let Some(message) = failure {
        orchestrator::fail_queued(conn, state, environment, &not_started(&name, Some(message)))
            .await?;
    }
    wake(conn, environment).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_name_the_database() {
        assert_eq!(
            not_started("main", Some("processeur sans AVX")),
            "La base main n'a pas démarré : processeur sans AVX"
        );
        assert_eq!(
            not_started("main", Some("  ")),
            "La base main n'a pas démarré : cause inconnue"
        );
        assert_eq!(
            not_ready("main"),
            "La base main n'est pas prête après 10 minutes."
        );
    }

    #[test]
    fn timeout_is_ten_minutes() {
        assert_eq!(READY_TIMEOUT_SECS, 600);
    }
}
