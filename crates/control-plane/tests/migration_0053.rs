//! Migration 0053 : environnement des deploy hooks et domaine genere par
//! environnement. Migration additive : chaque hook existant vise la
//! production de son projet, chaque environnement garde le reglage du
//! domaine genere de son projet ; aucune ligne existante n'est perdue.

mod common;

use sqlx::PgPool;
use uuid::Uuid;

/// Base migree jusqu'a 0052 (donnees saisies par `seed`), puis 0053.
async fn migrate_around<F, Fut>(seed: F) -> (PgPool, common::TestDb)
where
    F: FnOnce(PgPool) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let (db, pg) = common::bare_database().await;
    let mut before = sqlx::migrate!("./migrations");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < 53)
        .cloned()
        .collect();
    before.run(&db).await.expect("migrations jusqu'a 0052");
    seed(db.clone()).await;
    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .expect("migration 0053");
    (db, pg)
}

async fn add_project(db: &PgPool, id: Uuid, name: &str, generated: bool) {
    sqlx::query(
        "INSERT INTO projects (id, name, source_kind, build_kind, generated_domain) \
         VALUES ($1, $2, 'git', 'railpack', $3)",
    )
    .bind(id)
    .bind(name)
    .bind(generated)
    .execute(db)
    .await
    .unwrap();
}

async fn add_env(db: &PgPool, id: Uuid, project: Uuid, name: &str) {
    sqlx::query("INSERT INTO environments (id, project_id, name) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(project)
        .bind(name)
        .execute(db)
        .await
        .unwrap();
}

async fn add_hook(db: &PgPool, id: Uuid, project: Uuid) {
    sqlx::query(
        "INSERT INTO deploy_hooks (id, project_id, name, token_hash) \
         VALUES ($1, $2, 'CI', sha256($1::text::bytea))",
    )
    .bind(id)
    .bind(project)
    .execute(db)
    .await
    .unwrap();
}

#[tokio::test]
async fn existing_hooks_target_production_and_flags_follow_the_project() {
    let (p1, p2) = (Uuid::new_v4(), Uuid::new_v4());
    let (prod1, staging1, prod2) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (hook1, hook2) = (Uuid::new_v4(), Uuid::new_v4());
    let (db, _pg) = migrate_around(|db| async move {
        add_project(&db, p1, "web", true).await;
        add_project(&db, p2, "api", false).await;
        add_env(&db, prod1, p1, "production").await;
        add_env(&db, staging1, p1, "staging").await;
        add_env(&db, prod2, p2, "production").await;
        add_hook(&db, hook1, p1).await;
        add_hook(&db, hook2, p2).await;
    })
    .await;

    let target = |hook: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT environment_id FROM deploy_hooks WHERE id = $1",
            )
            .bind(hook)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(target(hook1).await, Some(prod1));
    assert_eq!(target(hook2).await, Some(prod2));

    let flag = |env: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, bool>("SELECT generated_domain FROM environments WHERE id = $1")
                .bind(env)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };
    assert!(flag(prod1).await);
    assert!(flag(staging1).await);
    assert!(!flag(prod2).await, "reglage du projet repris");
}

#[tokio::test]
async fn a_hook_never_targets_another_project_and_goes_with_its_environment() {
    let (p1, p2) = (Uuid::new_v4(), Uuid::new_v4());
    let (prod1, staging1, prod2) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let hook = Uuid::new_v4();
    let (db, _pg) = migrate_around(|db| async move {
        add_project(&db, p1, "web", true).await;
        add_project(&db, p2, "api", true).await;
        add_env(&db, prod1, p1, "production").await;
        add_env(&db, staging1, p1, "staging").await;
        add_env(&db, prod2, p2, "production").await;
        add_hook(&db, hook, p1).await;
    })
    .await;

    // Environnement d'un autre projet : refuse par la cle etrangere.
    let err = sqlx::query("UPDATE deploy_hooks SET environment_id = $2 WHERE id = $1")
        .bind(hook)
        .bind(prod2)
        .execute(&db)
        .await
        .expect_err("environnement d'un autre projet");
    assert_eq!(
        err.as_database_error().and_then(|e| e.constraint()),
        Some("deploy_hooks_environment_fk")
    );

    // Hook de staging : supprime avec son environnement, jamais reporte
    // sur la production.
    sqlx::query("UPDATE deploy_hooks SET environment_id = $2 WHERE id = $1")
        .bind(hook)
        .bind(staging1)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM environments WHERE id = $1")
        .bind(staging1)
        .execute(&db)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM deploy_hooks")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// Projet sans production au moment de la migration (cas defensif) : le
/// hook reste sans environnement et vise la production par defaut
/// (`COALESCE` de `hooks::lookup`).
#[tokio::test]
async fn hook_of_a_project_without_production_defaults_to_production() {
    let project = Uuid::new_v4();
    let hook = Uuid::new_v4();
    let (db, _pg) = migrate_around(|db| async move {
        add_project(&db, project, "web", true).await;
        add_env(&db, Uuid::new_v4(), project, "staging").await;
        add_hook(&db, hook, project).await;
    })
    .await;
    let target: Option<Uuid> =
        sqlx::query_scalar("SELECT environment_id FROM deploy_hooks WHERE id = $1")
            .bind(hook)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(target, None);
    let mut conn = db.acquire().await.unwrap();
    let found = control_plane::domain::projects::hooks::lookup(&mut conn, hook)
        .await
        .unwrap()
        .expect("hook trouve");
    assert_eq!(found.project, project);
    assert_eq!(found.environment, "production");
}
