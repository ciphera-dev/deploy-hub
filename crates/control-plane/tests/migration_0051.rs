//! Migration 0051 : placement des environnements, IP publiques des serveurs
//! et retraits d'environnement. Migration additive : chaque environnement
//! existant prend le serveur de son dernier deploiement, sinon le serveur
//! local ; aucune ligne existante n'est perdue.

mod common;

use sqlx::PgPool;
use uuid::Uuid;

const MIGRATION: &str = include_str!("../migrations/0051_environment_placement.sql");

/// Base migree jusqu'a 0050 (donnees saisies par `seed`), puis 0051.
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
        .filter(|m| m.version < 51)
        .cloned()
        .collect();
    before.run(&db).await.expect("migrations jusqu'a 0050");
    seed(db.clone()).await;
    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .expect("migration 0051");
    (db, pg)
}

async fn add_server(db: &PgPool, kind: &str, role: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, $2, $3, $4, $1::text)",
    )
    .bind(id)
    .bind(format!("{kind}-{}", id.simple()))
    .bind(kind)
    .bind(role)
    .execute(db)
    .await
    .unwrap();
    id
}

async fn add_user(db: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, email, password_hash, role) VALUES ($1, $2, 'x', 'owner')")
        .bind(id)
        .bind(format!("{id}@example.test"))
        .execute(db)
        .await
        .unwrap();
    id
}

/// Projet Git comme en v0.1 : source, branche de production.
async fn add_project(db: &PgPool, name: &str, owner: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects (id, name, source_kind, build_kind, created_by) \
         VALUES ($1, $2, 'git', 'railpack', $3)",
    )
    .bind(id)
    .bind(name)
    .bind(owner)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO git_sources (project_id, repository, branch) VALUES ($1, 'acme/app', 'main')",
    )
    .bind(id)
    .execute(db)
    .await
    .unwrap();
    id
}

async fn add_env(db: &PgPool, project: Uuid, name: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO environments (id, project_id, name) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(project)
        .bind(name)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO services (id, environment_id, name) VALUES ($1, $2, 'web')")
        .bind(Uuid::new_v4())
        .bind(id)
        .execute(db)
        .await
        .unwrap();
    id
}

/// Deploiement termine il y a `minutes_ago` minutes.
async fn add_deployment(
    db: &PgPool,
    project: Uuid,
    env: Uuid,
    server: Option<Uuid>,
    status: &str,
    minutes_ago: i32,
) {
    sqlx::query(
        "INSERT INTO deployments (id, project_id, environment_id, server_id, status, trigger, \
                                  branch, created_at) \
         VALUES ($1, $2, $3, $4, $5, 'push', 'main', now() - make_interval(mins => $6))",
    )
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(env)
    .bind(server)
    .bind(status)
    .bind(minutes_ago)
    .execute(db)
    .await
    .unwrap();
}

async fn placement(db: &PgPool, env: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT server_id FROM environments WHERE id = $1")
        .bind(env)
        .fetch_one(db)
        .await
        .unwrap()
}

/// Instruction de rattrapage de la migration (`UPDATE environments …;`).
fn backfill_statement() -> &'static str {
    let start = MIGRATION
        .find("UPDATE environments")
        .expect("rattrapage dans 0051");
    let len = MIGRATION[start..].find(';').expect("fin du rattrapage");
    &MIGRATION[start..=start + len]
}

#[derive(Clone, Copy, Default)]
struct Seeded {
    local: Uuid,
    remote: Uuid,
    revoked: Uuid,
    owner: Uuid,
    on_remote: Uuid,
    never: Uuid,
    lost_server: Uuid,
    on_revoked: Uuid,
    other_project: Uuid,
}

async fn seeded() -> (PgPool, common::TestDb, Seeded) {
    let cell = std::sync::Arc::new(std::sync::Mutex::new(Seeded::default()));
    let out = cell.clone();
    let (db, pg) = migrate_around(|db| async move {
        let local = add_server(&db, "local", "control").await;
        let remote = add_server(&db, "remote", "node").await;
        let revoked = add_server(&db, "remote", "node").await;
        let owner = add_user(&db).await;
        let shop = add_project(&db, "shop", owner).await;
        let blog = add_project(&db, "blog", owner).await;

        // Deploye sur le local, puis sur le distant ; un deploiement plus
        // recent encore en file (sans serveur) ne compte pas.
        let on_remote = add_env(&db, shop, "production").await;
        add_deployment(&db, shop, on_remote, Some(local), "success", 300).await;
        add_deployment(&db, shop, on_remote, Some(remote), "success", 120).await;
        add_deployment(&db, shop, on_remote, None, "queued", 1).await;

        // Jamais deploye.
        let never = add_env(&db, shop, "staging").await;

        // Deploye, puis son serveur a disparu (ON DELETE SET NULL).
        let lost_server = add_env(&db, shop, "preview").await;
        add_deployment(&db, shop, lost_server, None, "success", 60).await;

        // Dernier deploiement sur un serveur revoque.
        let on_revoked = add_env(&db, blog, "production").await;
        add_deployment(&db, blog, on_revoked, Some(remote), "success", 600).await;
        add_deployment(&db, blog, on_revoked, Some(revoked), "failed", 30).await;
        sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
            .bind(revoked)
            .execute(&db)
            .await
            .unwrap();

        let other_project = add_env(&db, blog, "staging").await;
        add_deployment(&db, blog, other_project, Some(local), "success", 10).await;

        *cell.lock().unwrap() = Seeded {
            local,
            remote,
            revoked,
            owner,
            on_remote,
            never,
            lost_server,
            on_revoked,
            other_project,
        };
    })
    .await;
    let s = *out.lock().unwrap();
    (db, pg, s)
}

#[tokio::test]
async fn migration_0051_places_existing_environments() {
    let (db, _pg, s) = seeded().await;

    assert_eq!(placement(&db, s.on_remote).await, Some(s.remote));
    assert_eq!(placement(&db, s.never).await, Some(s.local));
    assert_eq!(placement(&db, s.lost_server).await, Some(s.local));
    // Un serveur revoque ne recoit pas d'environnement : le dernier
    // deploiement sur un serveur actif l'emporte (ici le distant).
    assert_eq!(placement(&db, s.on_revoked).await, Some(s.remote));
    assert_eq!(placement(&db, s.other_project).await, Some(s.local));
    assert_ne!(placement(&db, s.on_revoked).await, Some(s.revoked));

    // Nouvelles colonnes vides.
    let empty: (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE branch IS NULL AND moving_from IS NULL \
                AND move_started_at IS NULL AND created_by IS NULL) FROM environments",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(empty, (5, 5));
    let ips: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM servers WHERE public_ipv4 IS NULL AND public_ipv6 IS NULL",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(ips, 3);
    let removals: i64 = sqlx::query_scalar("SELECT count(*) FROM environment_removals")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(removals, 0);

    // Aucune donnee perdue.
    let kept: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM projects), (SELECT count(*) FROM git_sources), \
                (SELECT count(*) FROM services), (SELECT count(*) FROM deployments), \
                (SELECT count(*) FROM deployments WHERE server_id IS NULL)",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(kept, (2, 2, 5, 7, 2));
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT created_by FROM projects WHERE name = 'shop'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(owner, Some(s.owner));
}

#[tokio::test]
async fn migration_0051_backfill_is_idempotent() {
    let (db, _pg, s) = seeded().await;
    // Placement choisi apres la migration : un nouveau passage du rattrapage
    // ne le touche pas, et ne change rien ailleurs.
    sqlx::query("UPDATE environments SET server_id = $1 WHERE id = $2")
        .bind(s.remote)
        .bind(s.never)
        .execute(&db)
        .await
        .unwrap();
    let before: Vec<(Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT id, server_id FROM environments ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    let changed = sqlx::query(sqlx::AssertSqlSafe(backfill_statement()))
        .execute(&db)
        .await
        .unwrap()
        .rows_affected();
    assert_eq!(changed, 0);
    let after: Vec<(Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT id, server_id FROM environments ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(before, after);

    // Une ligne restee NULL est rattrapee, les autres non.
    sqlx::query("UPDATE environments SET server_id = NULL WHERE id = $1")
        .bind(s.on_remote)
        .execute(&db)
        .await
        .unwrap();
    let changed = sqlx::query(sqlx::AssertSqlSafe(backfill_statement()))
        .execute(&db)
        .await
        .unwrap()
        .rows_affected();
    assert_eq!(changed, 1);
    assert_eq!(placement(&db, s.on_remote).await, Some(s.remote));
    assert_eq!(placement(&db, s.never).await, Some(s.remote));
}

#[tokio::test]
async fn migration_0051_without_servers_leaves_null() {
    let env = std::sync::Arc::new(std::sync::Mutex::new(Uuid::nil()));
    let out = env.clone();
    let (db, _pg) = migrate_around(|db| async move {
        let owner = add_user(&db).await;
        let project = add_project(&db, "shop", owner).await;
        let id = add_env(&db, project, "production").await;
        add_deployment(&db, project, id, None, "failed", 5).await;
        *env.lock().unwrap() = id;
    })
    .await;
    let id = *out.lock().unwrap();
    assert_eq!(placement(&db, id).await, None);
}

#[tokio::test]
async fn placement_columns_are_checked() {
    let (db, _pg, s) = seeded().await;
    let set = |sql: &'static str, env: Uuid| {
        let db = db.clone();
        async move { sqlx::query(sql).bind(env).execute(&db).await }
    };
    let branch = |value: &'static str, env: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query("UPDATE environments SET branch = $1 WHERE id = $2")
                .bind(value)
                .bind(env)
                .execute(&db)
                .await
        }
    };

    // Branche : garde-fou SQL ; la production lit la sienne dans git_sources.
    branch("feature/new-ui_2.0", s.never).await.unwrap();
    for bad in [
        "", "a b", "a\tb", "a\u{7}b", "a~1", "a^1", "a:b", "a?", "a*", "a[0]", "a\\b",
    ] {
        assert!(branch(bad, s.lost_server).await.is_err(), "{bad:?}");
    }
    let long: &'static str = Box::leak("b".repeat(256).into_boxed_str());
    assert!(branch(long, s.lost_server).await.is_err(), "trop longue");
    assert!(
        branch("release", s.on_remote).await.is_err(),
        "production sans branche propre"
    );
    // Une branche par environnement dans un projet, libre ailleurs.
    assert!(
        branch("feature/new-ui_2.0", s.lost_server).await.is_err(),
        "branche deja prise dans le projet"
    );
    branch("feature/new-ui_2.0", s.other_project).await.unwrap();

    // Deplacement : origine et date ensemble, origine differente du serveur.
    assert!(
        set(
            "UPDATE environments SET move_started_at = now() WHERE id = $1",
            s.never
        )
        .await
        .is_err()
    );
    sqlx::query("UPDATE environments SET moving_from = $1 WHERE id = $2")
        .bind(s.local)
        .bind(s.never)
        .execute(&db)
        .await
        .expect_err("origine sans date");
    sqlx::query("UPDATE environments SET moving_from = $1, move_started_at = now() WHERE id = $2")
        .bind(s.local)
        .bind(s.never)
        .execute(&db)
        .await
        .expect_err("origine = serveur actuel");
    sqlx::query("UPDATE environments SET moving_from = $1, move_started_at = now() WHERE id = $2")
        .bind(s.remote)
        .bind(s.never)
        .execute(&db)
        .await
        .unwrap();
    // Un serveur qui porte (ou quitte) un environnement ne se supprime pas.
    for server in [s.local, s.remote] {
        assert!(
            sqlx::query("DELETE FROM servers WHERE id = $1")
                .bind(server)
                .execute(&db)
                .await
                .is_err()
        );
    }

    // L'auteur peut etre supprime.
    let user = add_user(&db).await;
    sqlx::query("UPDATE environments SET created_by = $1 WHERE id = $2")
        .bind(user)
        .bind(s.lost_server)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(user)
        .execute(&db)
        .await
        .unwrap();
    let author: Option<Uuid> =
        sqlx::query_scalar("SELECT created_by FROM environments WHERE id = $1")
            .bind(s.lost_server)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(author, None);
}

#[tokio::test]
async fn public_ips_and_environment_removals_are_checked() {
    let (db, _pg, s) = seeded().await;
    let ip = |col: &'static str, value: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE servers SET {col} = $1::inet WHERE id = $2"
            )))
            .bind(value)
            .bind(s.remote)
            .execute(&db)
            .await
        }
    };
    ip("public_ipv4", "203.0.113.7").await.unwrap();
    ip("public_ipv6", "2001:db8::7").await.unwrap();
    assert!(ip("public_ipv4", "2001:db8::7").await.is_err(), "v6 en v4");
    assert!(ip("public_ipv6", "203.0.113.7").await.is_err(), "v4 en v6");

    let removal = |env: Uuid, server: Uuid, reason: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query(
                "INSERT INTO environment_removals (environment_id, project_id, server_id, \
                                                   purge_volumes, reason) \
                 VALUES ($1, $2, $3, false, $4)",
            )
            .bind(env)
            .bind(Uuid::new_v4())
            .bind(server)
            .bind(reason)
            .execute(&db)
            .await
        }
    };
    // Sans cle etrangere vers l'environnement : il peut deja etre supprime.
    let gone = Uuid::new_v4();
    removal(gone, s.revoked, "deleted").await.unwrap();
    removal(s.on_remote, s.revoked, "moved").await.unwrap();
    assert!(removal(gone, s.revoked, "moved").await.is_err(), "doublon");
    assert!(
        removal(Uuid::new_v4(), s.revoked, "other").await.is_err(),
        "raison inconnue"
    );
    assert!(
        removal(Uuid::new_v4(), Uuid::new_v4(), "deleted")
            .await
            .is_err(),
        "serveur inconnu"
    );
    // Les retraits suivent leur serveur.
    sqlx::query("DELETE FROM servers WHERE id = $1")
        .bind(s.revoked)
        .execute(&db)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM environment_removals")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}
