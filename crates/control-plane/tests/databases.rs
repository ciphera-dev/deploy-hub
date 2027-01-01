//! Domaine `databases` (v0.2, tranche 3, tache 2) : creation d'une base
//! managee (nom, version epinglee, stockage, serveur placable, agent v8),
//! mots de passe generes et scelles avec l'etiquette de leur ligne, lecture,
//! verrou, stockage qui ne fait que grandir, nom unique.
//! PostgreSQL requis (voir `common::database`).

mod common;

use control_plane::domain::databases::{DbError, DbState, NewDatabase, OpKind, Secrets, store};
use control_plane::domain::environments::ServerRefusal;
use control_plane::secrets::SecretBox;
use shared::databases::{Engine, MAX_NAME_LEN, image_for, valid_name, valid_password};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use zeroize::Zeroizing;

fn secret_box() -> SecretBox {
    SecretBox::from_identity(age::x25519::Identity::generate())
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

/// Serveur distant connecte en `proto_version` (NULL : jamais connecte).
async fn add_server(db: &PgPool, proto: Option<i32>) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint, proto_version, last_seen_at) \
         VALUES ($1, $2, 'remote', 'node', $1::text, $3, CASE WHEN $3 IS NULL THEN NULL ELSE now() END)",
    )
    .bind(id)
    .bind(format!("node-{}", id.simple()))
    .bind(proto)
    .execute(db)
    .await
    .unwrap();
    id
}

fn new_db<'a>(
    name: &'a str,
    engine: Engine,
    version: &'a str,
    server: Uuid,
    actor: Uuid,
) -> NewDatabase<'a> {
    NewDatabase {
        name,
        engine,
        version,
        server,
        storage_gb: 10,
        auto_created: false,
        actor,
    }
}

struct Ctx {
    db: PgPool,
    _pg: common::TestDb,
    secrets: SecretBox,
    server: Uuid,
    actor: Uuid,
}

impl Ctx {
    async fn new() -> Self {
        let (db, pg) = common::database().await;
        let server = add_server(&db, Some(8)).await;
        let actor = add_user(&db).await;
        Ctx {
            db,
            _pg: pg,
            secrets: secret_box(),
            server,
            actor,
        }
    }

    async fn conn(&self) -> sqlx::pool::PoolConnection<sqlx::Postgres> {
        self.db.acquire().await.unwrap()
    }

    async fn create(&self, name: &str, engine: Engine, version: &str) -> Result<Uuid, DbError> {
        let mut conn = self.conn().await;
        store::create(
            &mut conn,
            &self.secrets,
            new_db(name, engine, version, self.server, self.actor),
        )
        .await
    }
}

async fn sealed(conn: &mut PgConnection, id: Uuid) -> (Vec<u8>, Vec<u8>, Option<Vec<u8>>) {
    sqlx::query_as(
        "SELECT app_password_sealed, admin_password_sealed, replication_password_sealed \
         FROM databases WHERE id = $1",
    )
    .bind(id)
    .fetch_one(conn)
    .await
    .unwrap()
}

#[tokio::test]
async fn create_seals_three_passwords_for_postgresql() {
    let ctx = Ctx::new().await;
    let pg = ctx.create("main", Engine::Postgresql, "17").await.unwrap();
    let redis = ctx.create("cache", Engine::Redis, "8").await.unwrap();
    let mut conn = ctx.conn().await;

    let (app, admin, replication) = sealed(&mut conn, pg).await;
    assert!(!app.is_empty() && !admin.is_empty());
    assert!(
        replication.is_some(),
        "compte de replication pour PostgreSQL"
    );
    let (_, _, replication) = sealed(&mut conn, redis).await;
    assert!(replication.is_none(), "pas de replication hors PostgreSQL");

    let secrets = store::open_secrets(&mut conn, &ctx.secrets, pg)
        .await
        .unwrap();
    assert!(secrets.replication.is_some());
    let secrets = store::open_secrets(&mut conn, &ctx.secrets, redis)
        .await
        .unwrap();
    assert!(secrets.replication.is_none());

    // Lecture : etat voulu sans aucun secret.
    let found = store::get(&mut conn, pg)
        .await
        .unwrap()
        .expect("base creee");
    assert_eq!(found.name, "main");
    assert_eq!(found.engine, Engine::Postgresql);
    assert_eq!(found.version, "17");
    assert_eq!(
        Some(found.image.as_str()),
        image_for(Engine::Postgresql, "17")
    );
    assert_eq!(found.server_id, ctx.server);
    assert_eq!(found.storage_gb, 10);
    assert_eq!(found.state, DbState::Creating);
    assert!(found.link.is_none() && found.replicas.is_empty() && found.pending_op.is_none());
    assert!(!found.auto_created);
    let created_by: Option<Uuid> =
        sqlx::query_scalar("SELECT created_by FROM databases WHERE id = $1")
            .bind(pg)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    assert_eq!(created_by, Some(ctx.actor));

    let all = store::list(&mut conn).await.unwrap();
    let mut names: Vec<_> = all.iter().map(|d| d.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["cache", "main"]);

    // Lien, replicas et operation en attente remontent dans la lecture.
    let project = Uuid::new_v4();
    let env = Uuid::new_v4();
    sqlx::query("INSERT INTO projects (id, name, source_kind, build_kind) VALUES ($1, 'shop', 'git', 'railpack')")
        .bind(project)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO environments (id, project_id, name, server_id) VALUES ($1, $2, 'production', $3)")
        .bind(env)
        .bind(project)
        .bind(ctx.server)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO database_links (database_id, environment_id, variable) VALUES ($1, $2, 'DATABASE_URL')")
        .bind(pg)
        .bind(env)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO database_replicas (database_id, replica_index) VALUES ($1, 1), ($1, 2)",
    )
    .bind(pg)
    .execute(&mut *conn)
    .await
    .unwrap();
    let op = Uuid::new_v4();
    sqlx::query("INSERT INTO database_ops (id, database_id, kind) VALUES ($1, $2, 'restart')")
        .bind(op)
        .bind(pg)
        .execute(&mut *conn)
        .await
        .unwrap();
    let found = store::get(&mut conn, pg).await.unwrap().unwrap();
    let link = found.link.expect("lien");
    assert_eq!(
        (
            link.project_id,
            link.project.as_str(),
            link.environment_id,
            link.environment.as_str(),
            link.variable.as_str()
        ),
        (project, "shop", env, "production", "DATABASE_URL")
    );
    assert_eq!(
        found.replicas.iter().map(|r| r.index).collect::<Vec<_>>(),
        [1, 2]
    );
    let pending = found.pending_op.expect("operation en attente");
    assert_eq!((pending.id, pending.kind), (op, OpKind::Restart));
    assert_eq!(
        store::project_of(&mut conn, pg).await.unwrap(),
        Some(project)
    );
    assert_eq!(store::project_of(&mut conn, redis).await.unwrap(), None);
    assert!(matches!(
        store::ensure_no_pending_op(&mut conn, pg).await,
        Err(DbError::OpPending)
    ));
    store::ensure_no_pending_op(&mut conn, redis).await.unwrap();

    // Verrou : meme lecture, dans une transaction.
    let mut tx = ctx.db.begin().await.unwrap();
    let locked = store::lock(&mut tx, redis).await.unwrap().expect("verrou");
    assert_eq!(locked.name, "cache");
    assert!(
        store::lock(&mut tx, Uuid::new_v4())
            .await
            .unwrap()
            .is_none()
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn secrets_open_only_with_their_label() {
    let ctx = Ctx::new().await;
    let a = ctx.create("alpha", Engine::Postgresql, "16").await.unwrap();
    let b = ctx.create("beta", Engine::Postgresql, "16").await.unwrap();
    let mut conn = ctx.conn().await;
    let (app_a, admin_a, _) = sealed(&mut conn, a).await;

    // Le chiffre du compte application ne s'ouvre pas comme celui de
    // l'administration, ni comme celui d'une autre base.
    assert!(
        ctx.secrets
            .open_bound(format!("databases|{a}|admin").as_bytes(), &app_a)
            .is_err()
    );
    assert!(
        ctx.secrets
            .open_bound(format!("databases|{b}|app").as_bytes(), &app_a)
            .is_err()
    );
    assert!(
        ctx.secrets
            .open_bound(format!("databases|{a}|app").as_bytes(), &app_a)
            .is_ok()
    );

    // Chiffre recopie dans une autre colonne ou une autre ligne : illisible.
    sqlx::query("UPDATE databases SET admin_password_sealed = $2 WHERE id = $1")
        .bind(a)
        .bind(&app_a)
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(matches!(
        store::open_secrets(&mut conn, &ctx.secrets, a).await,
        Err(DbError::Seal)
    ));
    sqlx::query("UPDATE databases SET admin_password_sealed = $2 WHERE id = $1")
        .bind(b)
        .bind(&admin_a)
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(matches!(
        store::open_secrets(&mut conn, &ctx.secrets, b).await,
        Err(DbError::Seal)
    ));
    assert!(matches!(
        store::open_secrets(&mut conn, &ctx.secrets, Uuid::new_v4()).await,
        Err(DbError::NotFound)
    ));
}

#[tokio::test]
async fn generated_passwords_are_valid_and_distinct() {
    let ctx = Ctx::new().await;
    let a = ctx.create("alpha", Engine::Postgresql, "17").await.unwrap();
    let b = ctx.create("beta", Engine::Postgresql, "17").await.unwrap();
    let mut conn = ctx.conn().await;
    let mut all: Vec<Zeroizing<String>> = Vec::new();
    for id in [a, b] {
        let Secrets {
            app,
            admin,
            replication,
        } = store::open_secrets(&mut conn, &ctx.secrets, id)
            .await
            .unwrap();
        all.extend([app, admin, replication.expect("replication")]);
    }
    for p in &all {
        assert!(valid_password(p), "mot de passe hors format");
        assert_eq!(p.len(), 32);
    }
    for (i, p) in all.iter().enumerate() {
        for q in &all[i + 1..] {
            assert_ne!(p.as_str(), q.as_str(), "mots de passe distincts");
        }
    }
}

#[tokio::test]
async fn draining_or_revoked_server_is_refused() {
    let ctx = Ctx::new().await;
    let draining = add_server(&ctx.db, Some(8)).await;
    let revoked = add_server(&ctx.db, Some(8)).await;
    sqlx::query("UPDATE servers SET draining_at = now() WHERE id = $1")
        .bind(draining)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(revoked)
        .execute(&ctx.db)
        .await
        .unwrap();
    let mut conn = ctx.conn().await;
    for (server, refusal) in [
        (draining, ServerRefusal::Draining),
        (revoked, ServerRefusal::Revoked),
        (Uuid::new_v4(), ServerRefusal::Unknown),
    ] {
        let got = store::create(
            &mut conn,
            &ctx.secrets,
            new_db("main", Engine::Postgresql, "17", server, ctx.actor),
        )
        .await;
        assert!(
            matches!(got, Err(DbError::Server(r)) if r == refusal),
            "{refusal:?} attendu, obtenu {got:?}"
        );
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM databases")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn never_connected_or_v7_server_is_agent_outdated() {
    let ctx = Ctx::new().await;
    let never = add_server(&ctx.db, None).await;
    let v7 = add_server(&ctx.db, Some(7)).await;
    let offline_v7 = add_server(&ctx.db, Some(7)).await;
    sqlx::query("UPDATE servers SET last_seen_at = now() - interval '3 days' WHERE id = $1")
        .bind(offline_v7)
        .execute(&ctx.db)
        .await
        .unwrap();
    let mut conn = ctx.conn().await;
    for server in [never, v7, offline_v7] {
        assert!(matches!(
            store::check_agent(&mut conn, server).await,
            Err(DbError::AgentOutdated)
        ));
        let got = store::create(
            &mut conn,
            &ctx.secrets,
            new_db("main", Engine::Redis, "8", server, ctx.actor),
        )
        .await;
        assert!(matches!(got, Err(DbError::AgentOutdated)), "{got:?}");
    }
    store::check_agent(&mut conn, ctx.server).await.unwrap();
    ctx.create("main", Engine::Redis, "8").await.unwrap();
}

#[tokio::test]
async fn unknown_version_is_refused() {
    let ctx = Ctx::new().await;
    for (engine, version) in [
        (Engine::Postgresql, "15"),
        (Engine::Mysql, "8.0"),
        (Engine::Redis, ""),
        (Engine::Mongodb, "8.0 "),
    ] {
        assert!(matches!(
            ctx.create("main", engine, version).await,
            Err(DbError::UnknownVersion)
        ));
    }
    for name in [
        "Main",
        "a",
        "ciphera-x",
        "pg-main",
        "postgres",
        "main-",
        "ma--in",
    ] {
        assert!(matches!(
            ctx.create(name, Engine::Redis, "8").await,
            Err(DbError::InvalidName)
        ));
    }
    let mut conn = ctx.conn().await;
    let got = store::create(
        &mut conn,
        &ctx.secrets,
        NewDatabase {
            storage_gb: 30,
            ..new_db("main", Engine::Redis, "8", ctx.server, ctx.actor)
        },
    )
    .await;
    assert!(matches!(got, Err(DbError::InvalidStorage)));
}

#[tokio::test]
async fn name_taken_is_refused() {
    let ctx = Ctx::new().await;
    ctx.create("main", Engine::Postgresql, "17").await.unwrap();
    assert!(matches!(
        ctx.create("main", Engine::Redis, "8").await,
        Err(DbError::NameTaken)
    ));
}

#[tokio::test]
async fn storage_can_only_grow() {
    let ctx = Ctx::new().await;
    let id = ctx.create("main", Engine::Mariadb, "11.4").await.unwrap();
    let mut conn = ctx.conn().await;
    store::set_storage(&mut conn, id, 50).await.unwrap();
    store::set_storage(&mut conn, id, 50).await.unwrap();
    assert!(matches!(
        store::set_storage(&mut conn, id, 20).await,
        Err(DbError::StorageShrink)
    ));
    assert!(matches!(
        store::set_storage(&mut conn, id, 60).await,
        Err(DbError::InvalidStorage)
    ));
    assert!(matches!(
        store::set_storage(&mut conn, Uuid::new_v4(), 100).await,
        Err(DbError::NotFound)
    ));
    let found = store::get(&mut conn, id).await.unwrap().unwrap();
    assert_eq!(found.storage_gb, 50);

    // D15 : pas de changement de stockage pendant une operation.
    sqlx::query("INSERT INTO database_ops (id, database_id, kind) VALUES ($1, $2, 'restart')")
        .bind(Uuid::new_v4())
        .bind(id)
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(matches!(
        store::set_storage(&mut conn, id, 100).await,
        Err(DbError::OpPending)
    ));
}

#[tokio::test]
async fn unique_name_adds_a_suffix_within_31_chars() {
    let ctx = Ctx::new().await;
    let mut conn = ctx.conn().await;
    assert_eq!(
        store::unique_name(&mut conn, "shop-db").await.unwrap(),
        "shop-db"
    );
    ctx.create("shop-db", Engine::Postgresql, "17")
        .await
        .unwrap();
    assert_eq!(
        store::unique_name(&mut conn, "shop-db").await.unwrap(),
        "shop-db-2"
    );
    ctx.create("shop-db-2", Engine::Postgresql, "17")
        .await
        .unwrap();
    assert_eq!(
        store::unique_name(&mut conn, "shop-db").await.unwrap(),
        "shop-db-3"
    );

    // Nom long : coupe pour que le suffixe tienne, sans `-` final.
    let long = "a234567890123456789012345678-x1"; // 31 caracteres
    assert!(valid_name(long));
    ctx.create(long, Engine::Redis, "8").await.unwrap();
    let next = store::unique_name(&mut conn, long).await.unwrap();
    assert!(next.len() <= MAX_NAME_LEN, "{next}");
    assert!(valid_name(&next), "{next}");
    assert_ne!(next, long);
    assert!(next.ends_with("-2"), "{next}");
    ctx.create(&next, Engine::Redis, "8").await.unwrap();
    let third = store::unique_name(&mut conn, long).await.unwrap();
    assert!(third.len() <= MAX_NAME_LEN && valid_name(&third), "{third}");
    assert!(third.ends_with("-3"), "{third}");

    // Coupe qui tomberait sur un `-` : retire.
    let dash = "a23456789012345678901234567-xy"; // 30 caracteres
    ctx.create(dash, Engine::Redis, "8").await.unwrap();
    let next = store::unique_name(&mut conn, dash).await.unwrap();
    assert!(next.len() <= MAX_NAME_LEN && valid_name(&next), "{next}");
}

#[test]
fn secrets_debug_is_masked() {
    let secrets = Secrets {
        app: Zeroizing::new(format!("{}{}", "App", "q".repeat(29))),
        admin: Zeroizing::new(format!("{}{}", "Adm", "w".repeat(29))),
        replication: Some(Zeroizing::new(format!("{}{}", "Rep", "z".repeat(29)))),
    };
    let shown = format!("{secrets:?} {secrets:#?}");
    for p in ["Appqqqq", "Admwwww", "Repzzzz"] {
        assert!(
            !shown.contains(p),
            "Debug de Secrets laisse passer une valeur"
        );
    }
}
