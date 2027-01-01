//! Migration 0054 : bases de donnees managees (v0.2, tranche 3). Migration
//! additive : tables nouvelles et colonne `project_variables.database_id`
//! nullable ; les variables existantes restent intactes.

mod common;

use sqlx::PgPool;
use uuid::Uuid;

/// Image du catalogue de forme valide pour les contraintes SQL (aucune
/// image n'est tiree ici : seule la forme `@sha256:<64 hex>` compte).
const IMAGE: &str = "docker.io/library/redis:8@sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// Base migree jusqu'a 0053 (donnees saisies par `seed`), puis 0054.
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
        .filter(|m| m.version < 54)
        .cloned()
        .collect();
    before.run(&db).await.expect("migrations jusqu'a 0053");
    seed(db.clone()).await;
    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .expect("migration 0054");
    (db, pg)
}

async fn add_project(db: &PgPool, id: Uuid, name: &str) {
    sqlx::query(
        "INSERT INTO projects (id, name, source_kind, build_kind) \
         VALUES ($1, $2, 'git', 'railpack')",
    )
    .bind(id)
    .bind(name)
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

async fn add_database(db: &PgPool, server: Uuid, name: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO databases (id, name, engine, version, image, server_id, storage_gb, \
                                app_password_sealed, admin_password_sealed) \
         VALUES ($1, $2, 'redis', '8', $3, $4, 10, '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(name)
    .bind(IMAGE)
    .bind(server)
    .execute(db)
    .await
    .unwrap();
    id
}

/// Ligne de `project_variables` : id, cle, secret, valeur, chiffre, base.
type VariableRow = (
    Uuid,
    String,
    bool,
    Option<String>,
    Option<Vec<u8>>,
    Option<Uuid>,
);

fn constraint(err: &sqlx::Error) -> Option<&str> {
    err.as_database_error().and_then(|e| e.constraint())
}

#[tokio::test]
async fn migration_0054_is_additive() {
    let project = Uuid::new_v4();
    let env = Uuid::new_v4();
    let (public, secret) = (Uuid::new_v4(), Uuid::new_v4());
    let (db, _pg) = migrate_around(|db| async move {
        add_project(&db, project, "web").await;
        add_env(&db, env, project, "production").await;
        sqlx::query(
            "INSERT INTO project_variables (id, environment_id, key, secret, value, updated_at) \
             VALUES ($1, $2, 'PORT', false, '8080', now())",
        )
        .bind(public)
        .bind(env)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO project_variables (id, environment_id, key, secret, value_sealed, updated_at) \
             VALUES ($1, $2, 'DATABASE_URL', true, '\\x0102', now())",
        )
        .bind(secret)
        .bind(env)
        .execute(&db)
        .await
        .unwrap();
    })
    .await;

    let rows: Vec<VariableRow> = sqlx::query_as(
        "SELECT id, key, secret, value, value_sealed, database_id \
             FROM project_variables ORDER BY key",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                secret,
                "DATABASE_URL".to_owned(),
                true,
                None,
                Some(vec![1, 2]),
                None
            ),
            (
                public,
                "PORT".to_owned(),
                false,
                Some("8080".to_owned()),
                None,
                None
            ),
        ]
    );
    for table in [
        "databases",
        "database_links",
        "database_replicas",
        "database_ops",
        "database_removals",
    ] {
        let n: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(n, 0, "{table} vide apres la migration");
    }
}

#[tokio::test]
async fn managed_variable_must_be_secret() {
    let project = Uuid::new_v4();
    let env = Uuid::new_v4();
    let (db, _pg) = migrate_around(|db| async move {
        add_project(&db, project, "web").await;
        add_env(&db, env, project, "production").await;
    })
    .await;
    let server = add_server(&db).await;
    let database = add_database(&db, server, "cache").await;

    let err = sqlx::query(
        "INSERT INTO project_variables (id, environment_id, key, secret, value, updated_at, database_id) \
         VALUES ($1, $2, 'REDIS_URL', false, 'redis://x', now(), $3)",
    )
    .bind(Uuid::new_v4())
    .bind(env)
    .bind(database)
    .execute(&db)
    .await
    .expect_err("variable geree en clair");
    assert_eq!(constraint(&err), Some("project_variables_managed_secret"));

    sqlx::query(
        "INSERT INTO project_variables (id, environment_id, key, secret, value_sealed, updated_at, database_id) \
         VALUES ($1, $2, 'REDIS_URL', true, '\\x01', now(), $3)",
    )
    .bind(Uuid::new_v4())
    .bind(env)
    .bind(database)
    .execute(&db)
    .await
    .expect("variable geree secrete");

    // La variable geree part avec sa base.
    sqlx::query("DELETE FROM databases WHERE id = $1")
        .bind(database)
        .execute(&db)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM project_variables")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn one_pending_op_per_database() {
    let (db, _pg) = migrate_around(|_| async {}).await;
    let server = add_server(&db).await;
    let database = add_database(&db, server, "cache").await;
    let other = add_database(&db, server, "queue").await;

    let restart = |id: Uuid, database: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query(
                "INSERT INTO database_ops (id, database_id, kind) VALUES ($1, $2, 'restart')",
            )
            .bind(id)
            .bind(database)
            .execute(&db)
            .await
        }
    };
    let first = Uuid::new_v4();
    restart(first, database).await.expect("premiere operation");
    let err = restart(Uuid::new_v4(), database)
        .await
        .expect_err("seconde operation en attente");
    assert_eq!(constraint(&err), Some("database_ops_one_pending"));
    restart(Uuid::new_v4(), other)
        .await
        .expect("une operation par base, pas pour toute l'instance");

    // Une rotation porte toujours son mot de passe scelle.
    let err =
        sqlx::query("INSERT INTO database_ops (id, database_id, kind) VALUES ($1, $2, 'rotate')")
            .bind(Uuid::new_v4())
            .bind(other)
            .execute(&db)
            .await
            .expect_err("rotation sans mot de passe");
    assert!(err.as_database_error().is_some());

    sqlx::query("UPDATE database_ops SET finished_at = now(), outcome = 'done' WHERE id = $1")
        .bind(first)
        .execute(&db)
        .await
        .unwrap();
    restart(Uuid::new_v4(), database)
        .await
        .expect("nouvelle operation apres la fin de la premiere");
}
