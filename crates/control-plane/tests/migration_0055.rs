//! Migration 0055 : suivi des envois des operations de base et debut du
//! dernier passage en `creating` (v0.2, tranche 3, tache 18). Migration
//! additive : les bases et operations existantes restent intactes.

mod common;

use sqlx::PgPool;
use uuid::Uuid;

/// Image de forme valide pour les contraintes SQL (aucune image n'est tiree).
const IMAGE: &str = "docker.io/library/redis:8@sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// Base migree jusqu'a 0054 (donnees saisies par `seed`), puis 0055.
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
        .filter(|m| m.version < 55)
        .cloned()
        .collect();
    before.run(&db).await.expect("migrations jusqu'a 0054");
    seed(db.clone()).await;
    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .expect("migration 0055");
    (db, pg)
}

async fn add_server(db: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, $2, 'remote', 'node', $1::text)",
    )
    .bind(id)
    .bind(format!("node-{}", id.simple()))
    .execute(db)
    .await
    .unwrap();
    id
}

async fn add_database(db: &PgPool, id: Uuid, server: Uuid, name: &str, state: &str) {
    sqlx::query(
        "INSERT INTO databases (id, name, engine, version, image, server_id, storage_gb, \
                                app_password_sealed, admin_password_sealed, state, created_at) \
         VALUES ($1, $2, 'redis', '8', $3, $4, 10, '\\x00', '\\x00', $5, \
                 now() - interval '3 hours')",
    )
    .bind(id)
    .bind(name)
    .bind(IMAGE)
    .bind(server)
    .bind(state)
    .execute(db)
    .await
    .unwrap();
}

#[tokio::test]
async fn migration_0055_is_additive() {
    let op = Uuid::new_v4();
    let (creating, running) = (Uuid::new_v4(), Uuid::new_v4());
    let (db, _pg) = migrate_around(|db| async move {
        let server = add_server(&db).await;
        add_database(&db, creating, server, "cache", "creating").await;
        add_database(&db, running, server, "main", "running").await;
        sqlx::query("INSERT INTO database_ops (id, database_id, kind) VALUES ($1, $2, 'restart')")
            .bind(op)
            .bind(running)
            .execute(&db)
            .await
            .unwrap();
    })
    .await;

    // Debut du passage en `creating` : la creation, pour toute base existante.
    let same: Vec<bool> =
        sqlx::query_scalar("SELECT creating_since = created_at FROM databases ORDER BY name")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(same, [true, true]);

    // Operation en attente : aucun envoi compte, renvoi du tout de suite.
    let row: (String, i32, Option<i64>, Option<i64>, bool) = sqlx::query_as(
        "SELECT kind, attempts, extract(epoch FROM last_sent_at)::int8, \
                extract(epoch FROM next_attempt_at)::int8, finished_at IS NULL \
         FROM database_ops WHERE id = $1",
    )
    .bind(op)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(row, ("restart".into(), 0, None, None, true));

    // Une base neuve part avec son debut de creation.
    let server = add_server(&db).await;
    let fresh = Uuid::new_v4();
    add_database(&db, fresh, server, "fresh", "creating").await;
    let set: bool =
        sqlx::query_scalar("SELECT creating_since IS NOT NULL FROM databases WHERE id = $1")
            .bind(fresh)
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(set);
    let refused = sqlx::query("UPDATE database_ops SET attempts = -1 WHERE id = $1")
        .bind(op)
        .execute(&db)
        .await;
    assert!(refused.is_err(), "nombre d'envois negatif accepte");
}
