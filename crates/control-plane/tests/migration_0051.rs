//! Migration 0051 : placement des environnements, IP publiques des serveurs,
//! retraits d'environnement et volumes restes sur un serveur. Migration
//! additive : chaque environnement existant prend le serveur de son dernier
//! deploiement sur un serveur non revoque, sinon le serveur local ; aucune
//! ligne existante n'est perdue.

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

/// Nom de la contrainte (ou de l'index unique) qui a refuse l'ecriture.
#[track_caller]
fn refused_by<T: std::fmt::Debug>(res: Result<T, sqlx::Error>) -> String {
    let err = res.expect_err("ecriture refusee attendue");
    err.as_database_error()
        .and_then(|e| e.constraint())
        .unwrap_or_else(|| panic!("refus sans contrainte nommee : {err}"))
        .to_string()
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

/// Deploiement cree `minutes_before` minutes avant une date fixe : deux
/// appels avec la meme valeur ont le meme `created_at`.
async fn add_deployment(
    db: &PgPool,
    project: Uuid,
    env: Uuid,
    server: Option<Uuid>,
    status: &str,
    minutes_before: i32,
) {
    sqlx::query(
        "INSERT INTO deployments (id, project_id, environment_id, server_id, status, trigger, \
                                  branch, created_at) \
         VALUES ($1, $2, $3, $4, $5, 'push', 'main', \
                 timestamptz '2026-11-01 12:00:00+00' - make_interval(mins => $6))",
    )
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(env)
    .bind(server)
    .bind(status)
    .bind(minutes_before)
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
    draining: Uuid,
    owner: Uuid,
    shop: Uuid,
    on_remote: Uuid,
    never: Uuid,
    lost_server: Uuid,
    last_on_revoked: Uuid,
    other_project: Uuid,
    tie: Uuid,
    only_revoked: Uuid,
    on_draining: Uuid,
    running: Uuid,
}

async fn seeded() -> (PgPool, common::TestDb, Seeded) {
    let cell = std::sync::Arc::new(std::sync::Mutex::new(Seeded::default()));
    let out = cell.clone();
    let (db, pg) = migrate_around(|db| async move {
        let local = add_server(&db, "local", "control").await;
        let remote = add_server(&db, "remote", "node").await;
        let revoked = add_server(&db, "remote", "node").await;
        let draining = add_server(&db, "remote", "node").await;
        let owner = add_user(&db).await;
        let shop = add_project(&db, "shop", owner).await;
        let blog = add_project(&db, "blog", owner).await;
        let api = add_project(&db, "api", owner).await;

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

        // Dernier deploiement sur un serveur revoque, le precedent sur le
        // distant : le distant.
        let last_on_revoked = add_env(&db, blog, "production").await;
        add_deployment(&db, blog, last_on_revoked, Some(remote), "success", 600).await;
        add_deployment(&db, blog, last_on_revoked, Some(revoked), "failed", 30).await;

        let other_project = add_env(&db, blog, "staging").await;
        add_deployment(&db, blog, other_project, Some(local), "success", 10).await;

        // Deux deploiements a la meme date : le plus grand numero (insere en
        // second) l'emporte.
        let tie = add_env(&db, api, "production").await;
        add_deployment(&db, api, tie, Some(draining), "success", 50).await;
        add_deployment(&db, api, tie, Some(remote), "success", 50).await;

        // Seul deploiement sur un serveur revoque : le local.
        let only_revoked = add_env(&db, api, "staging").await;
        add_deployment(&db, api, only_revoked, Some(revoked), "success", 40).await;

        // Serveur en drainage : il garde ses environnements (D2).
        let on_draining = add_env(&db, api, "preview").await;
        add_deployment(&db, api, on_draining, Some(draining), "success", 20).await;

        // Deploiement en cours : il compte.
        let running = add_env(&db, api, "qa").await;
        add_deployment(&db, api, running, Some(local), "success", 90).await;
        add_deployment(&db, api, running, Some(remote), "running", 5).await;

        sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
            .bind(revoked)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("UPDATE servers SET draining_at = now() WHERE id = $1")
            .bind(draining)
            .execute(&db)
            .await
            .unwrap();

        *cell.lock().unwrap() = Seeded {
            local,
            remote,
            revoked,
            draining,
            owner,
            shop,
            on_remote,
            never,
            lost_server,
            last_on_revoked,
            other_project,
            tie,
            only_revoked,
            on_draining,
            running,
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
    assert_eq!(placement(&db, s.other_project).await, Some(s.local));
    // Un serveur revoque ne recoit pas d'environnement : le dernier
    // deploiement sur un serveur actif l'emporte, sinon le local.
    assert_eq!(placement(&db, s.last_on_revoked).await, Some(s.remote));
    assert_eq!(placement(&db, s.only_revoked).await, Some(s.local));
    assert_eq!(placement(&db, s.tie).await, Some(s.remote));
    assert_eq!(placement(&db, s.on_draining).await, Some(s.draining));
    assert_eq!(placement(&db, s.running).await, Some(s.remote));
    let on_revoked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM environments WHERE server_id = $1")
            .bind(s.revoked)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(on_revoked, 0);

    // Nouvelles colonnes vides.
    let empty: (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE branch IS NULL AND moving_from IS NULL \
                AND move_started_at IS NULL AND created_by IS NULL) FROM environments",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(empty, (9, 9));
    let ips: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM servers WHERE public_ipv4 IS NULL AND public_ipv6 IS NULL",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(ips, 4);
    let new_rows: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM environment_removals), \
                (SELECT count(*) FROM environment_leftovers)",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(new_rows, (0, 0));

    // Aucune donnee perdue.
    let kept: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM projects), (SELECT count(*) FROM git_sources), \
                (SELECT count(*) FROM services), (SELECT count(*) FROM deployments), \
                (SELECT count(*) FROM deployments WHERE server_id IS NULL)",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(kept, (3, 3, 9, 13, 2));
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
async fn migration_0051_without_local_server_leaves_undeployed_null() {
    let ids = std::sync::Arc::new(std::sync::Mutex::new((
        Uuid::nil(),
        Uuid::nil(),
        Uuid::nil(),
    )));
    let out = ids.clone();
    let (db, _pg) = migrate_around(|db| async move {
        let remote = add_server(&db, "remote", "node").await;
        let owner = add_user(&db).await;
        let project = add_project(&db, "shop", owner).await;
        let deployed = add_env(&db, project, "production").await;
        add_deployment(&db, project, deployed, Some(remote), "success", 5).await;
        let never = add_env(&db, project, "staging").await;
        *ids.lock().unwrap() = (remote, deployed, never);
    })
    .await;
    let (remote, deployed, never) = *out.lock().unwrap();
    assert_eq!(placement(&db, deployed).await, Some(remote));
    // Pas de serveur local : placement au premier besoin (domaine).
    assert_eq!(placement(&db, never).await, None);
}

#[tokio::test]
async fn placement_columns_are_checked() {
    let (db, _pg, s) = seeded().await;
    let branch = |value: String, env: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query("UPDATE environments SET branch = $1 WHERE id = $2")
                .bind(value)
                .bind(env)
                .execute(&db)
                .await
        }
    };
    let moving = |from: Option<Uuid>, started: bool, env: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query(
                "UPDATE environments SET moving_from = $1, \
                        move_started_at = CASE WHEN $2 THEN now() END WHERE id = $3",
            )
            .bind(from)
            .bind(started)
            .bind(env)
            .execute(&db)
            .await
        }
    };

    // Branche : meme regle que `shared::validate::branch`.
    for good in ["feature/new-ui_2.0", "_x", "v1.2", "a-b"] {
        branch(good.into(), s.lost_server).await.unwrap();
        assert!(shared::validate::branch(good).is_ok(), "{good}");
    }
    branch("b".repeat(255), s.lost_server).await.unwrap();
    for bad in [
        String::new(),
        "a b".into(),
        "a\tb".into(),
        "a\u{7}b".into(),
        "a~1".into(),
        "a^1".into(),
        "a:b".into(),
        "a?".into(),
        "a*".into(),
        "a[0]".into(),
        "a\\b".into(),
        "a@{1}".into(),
        "-x".into(),
        "/x".into(),
        ".x".into(),
        "x/".into(),
        "x.".into(),
        "x.lock".into(),
        "a..b".into(),
        "a//b".into(),
        "a/.b".into(),
        "a.lock/b".into(),
        "caf\u{e9}".into(),
        "b".repeat(256),
    ] {
        assert!(shared::validate::branch(&bad).is_err(), "{bad:?}");
        assert_eq!(
            refused_by(branch(bad.clone(), s.never).await),
            "environments_branch_format",
            "{bad:?}"
        );
    }
    assert_eq!(
        refused_by(branch("release".into(), s.on_remote).await),
        "environments_production_branch"
    );
    // Une branche par environnement dans un projet, libre ailleurs.
    branch("feature/x".into(), s.never).await.unwrap();
    assert_eq!(
        refused_by(branch("feature/x".into(), s.lost_server).await),
        "environments_branch_per_project"
    );
    branch("feature/x".into(), s.other_project).await.unwrap();

    // Deplacement : origine et date ensemble, origine differente du serveur
    // (connu).
    assert_eq!(
        refused_by(moving(None, true, s.never).await),
        "environments_move_pair"
    );
    assert_eq!(
        refused_by(moving(Some(s.remote), false, s.never).await),
        "environments_move_pair"
    );
    assert_eq!(
        refused_by(moving(Some(s.local), true, s.never).await),
        "environments_move_other"
    );
    sqlx::query("UPDATE environments SET server_id = NULL WHERE id = $1")
        .bind(s.lost_server)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        refused_by(moving(Some(s.remote), true, s.lost_server).await),
        "environments_move_other"
    );

    // Un serveur qui porte un environnement ne se supprime pas...
    assert_eq!(
        refused_by(
            sqlx::query("DELETE FROM servers WHERE id = $1")
                .bind(s.draining)
                .execute(&db)
                .await
        ),
        "environments_server_fk"
    );
    // ... ni celui qu'un environnement quitte (seul lien de ce serveur).
    let spare = add_server(&db, "remote", "node").await;
    moving(Some(spare), true, s.never).await.unwrap();
    assert_eq!(
        refused_by(
            sqlx::query("DELETE FROM servers WHERE id = $1")
                .bind(spare)
                .execute(&db)
                .await
        ),
        "environments_moving_from_fk"
    );

    // L'auteur peut etre supprime.
    let user = add_user(&db).await;
    sqlx::query("UPDATE environments SET created_by = $1 WHERE id = $2")
        .bind(user)
        .bind(s.tie)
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
            .bind(s.tie)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(author, None);
}

#[tokio::test]
async fn public_ips_are_host_addresses() {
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
    ip("public_ipv4", "203.0.113.8/32").await.unwrap();
    ip("public_ipv6", "2001:db8::7").await.unwrap();
    ip("public_ipv6", "2001:db8::8/128").await.unwrap();
    for (col, value, constraint) in [
        ("public_ipv4", "2001:db8::7", "servers_public_ipv4_host"),
        ("public_ipv4", "203.0.113.0/24", "servers_public_ipv4_host"),
        ("public_ipv6", "203.0.113.7", "servers_public_ipv6_host"),
        ("public_ipv6", "2001:db8::/64", "servers_public_ipv6_host"),
    ] {
        assert_eq!(refused_by(ip(col, value).await), constraint, "{value}");
    }
}

#[tokio::test]
async fn environment_removals_are_checked() {
    let (db, _pg, s) = seeded().await;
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
    assert_eq!(
        refused_by(removal(gone, s.revoked, "moved").await),
        "environment_removals_pkey"
    );
    assert_eq!(
        refused_by(removal(Uuid::new_v4(), s.revoked, "other").await),
        "environment_removals_reason"
    );
    assert_eq!(
        refused_by(removal(Uuid::new_v4(), Uuid::new_v4(), "deleted").await),
        "environment_removals_server_fk"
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

#[tokio::test]
async fn environment_leftovers_outlive_the_environment() {
    let (db, _pg, s) = seeded().await;
    let leftover = |env: Uuid, server: Uuid, name: &'static str, reason: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query(
                "INSERT INTO environment_leftovers (environment_id, project_id, \
                                                    environment_name, server_id, reason) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(env)
            .bind(s.shop)
            .bind(name)
            .bind(server)
            .bind(reason)
            .execute(&db)
            .await
        }
    };
    let count = |sql: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };

    // Deplacement termine sans purge (D6), puis repli d'un agent v7 sur un
    // autre serveur pour le meme environnement.
    leftover(s.never, s.revoked, "staging", "moved")
        .await
        .unwrap();
    leftover(s.never, s.draining, "staging", "deleted")
        .await
        .unwrap();
    assert_eq!(
        refused_by(leftover(s.never, s.revoked, "staging", "moved").await),
        "environment_leftovers_pkey"
    );
    assert_eq!(
        refused_by(leftover(s.lost_server, s.revoked, "preview", "other").await),
        "environment_leftovers_reason"
    );
    assert_eq!(
        refused_by(leftover(s.lost_server, s.revoked, "Preview!", "moved").await),
        "environment_leftovers_name"
    );
    assert_eq!(
        refused_by(leftover(s.lost_server, Uuid::new_v4(), "preview", "moved").await),
        "environment_leftovers_server_fk"
    );
    assert_eq!(
        refused_by(
            sqlx::query(
                "INSERT INTO environment_leftovers (environment_id, project_id, \
                                                    environment_name, server_id, reason) \
                 VALUES ($1, $2, 'x', $3, 'moved')",
            )
            .bind(Uuid::new_v4())
            .bind(Uuid::new_v4())
            .bind(s.revoked)
            .execute(&db)
            .await
        ),
        "environment_leftovers_project_fk"
    );
    // Purge notee, jamais avant le retrait.
    assert_eq!(
        refused_by(
            sqlx::query(
                "UPDATE environment_leftovers SET purged_at = left_at - interval '1 second' \
                 WHERE environment_id = $1",
            )
            .bind(s.never)
            .execute(&db)
            .await
        ),
        "environment_leftovers_purged_after"
    );
    sqlx::query(
        "UPDATE environment_leftovers SET purged_at = now() \
         WHERE environment_id = $1 AND server_id = $2",
    )
    .bind(s.never)
    .bind(s.draining)
    .execute(&db)
    .await
    .unwrap();

    // La ligne survit a l'environnement supprime.
    sqlx::query("DELETE FROM environments WHERE id = $1")
        .bind(s.never)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        count("SELECT count(*) FROM environment_leftovers WHERE environment_name = 'staging'")
            .await,
        2
    );
    // Elle suit son serveur et son projet.
    sqlx::query("DELETE FROM servers WHERE id = $1")
        .bind(s.revoked)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(count("SELECT count(*) FROM environment_leftovers").await, 1);
    sqlx::query("DELETE FROM projects WHERE id = $1")
        .bind(s.shop)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(count("SELECT count(*) FROM environment_leftovers").await, 0);
}
