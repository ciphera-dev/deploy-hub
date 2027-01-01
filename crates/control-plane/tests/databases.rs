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

// --- Envoi aux agents, accuses, rotation, cycle de vie (tache 9) ----------

mod live {
    use std::sync::LazyLock;

    use control_plane::auth::password;
    use control_plane::domain::databases::{DbError, DbState, NewDatabase, link, ops, store};
    use control_plane::domain::deployments::orchestrator::on_agent_message;
    use control_plane::domain::environments::{self as envs, EnvError};
    use control_plane::state::AppState;
    use proto::{
        AgentState, AgentToControl, ControlToAgent, DatabaseOpKind, DatabaseSpec, DatabaseState,
        DatabaseStatus, ReplicaStatus,
    };
    use serde_json::{Value, json};
    use shared::databases::{Engine, valid_password};
    use shared::ids::{DatabaseId, ServerId};
    use tokio::sync::mpsc::Receiver;
    use uuid::Uuid;

    use crate::common::{self, api::Req, api::call};

    /// Mot de passe des comptes du panneau, tire a l'execution.
    static PASSWORD: LazyLock<String> =
        LazyLock::new(|| ["essai-", &Uuid::new_v4().simple().to_string()].concat());

    async fn server(state: &AppState, name: &str) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO servers (id, name, kind, role, cert_fingerprint, public_ipv4, \
                                  proto_version, last_seen_at) \
             VALUES ($1, $2, 'remote', 'node', $1::text, '198.51.100.9'::inet, 8, now())",
        )
        .bind(id)
        .bind(name)
        .execute(&state.db)
        .await
        .unwrap();
        id
    }

    async fn login(state: &AppState, role: &str) -> (Uuid, (String, String)) {
        let id = Uuid::new_v4();
        let email = format!("{role}-{}@example.com", id.simple());
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) \
             VALUES ($1, $2, $3, $4, 'Test', now())",
        )
        .bind(id)
        .bind(&email)
        .bind(password::hash(&PASSWORD).unwrap())
        .bind(role)
        .execute(&state.db)
        .await
        .unwrap();
        let r = call(
            state,
            "POST",
            "/api/auth/login",
            Req {
                body: Some(json!({ "email": email, "password": PASSWORD.as_str() })),
                ..Req::default()
            },
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.raw);
        (id, (r.token(), r.csrf()))
    }

    async fn send(
        state: &AppState,
        session: &(String, String),
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> common::api::Reply {
        call(
            state,
            method,
            path,
            Req {
                cookie: Some(&session.0),
                csrf: Some(&session.1),
                body,
                ..Req::default()
            },
        )
        .await
    }

    /// Deux serveurs v8 connectes (A et B), un proprietaire connecte, un
    /// projet image `web` dont la production et `staging` sont sur A.
    struct Live {
        state: AppState,
        _pg: common::TestDb,
        owner: Uuid,
        session: (String, String),
        project: Uuid,
        production: Uuid,
        staging: Uuid,
        a: Uuid,
        b: Uuid,
        rx_a: Receiver<ControlToAgent>,
        rx_b: Receiver<ControlToAgent>,
    }

    async fn live() -> Live {
        let (state, pg) = common::state().await;
        let a = server(&state, "noeud-a").await;
        let b = server(&state, "noeud-b").await;
        let rx_a = state.agents.attach_channel(ServerId(a));
        let rx_b = state.agents.attach_channel(ServerId(b));
        let (owner, session) = login(&state, "owner").await;
        let r = send(
            &state,
            &session,
            "POST",
            "/api/projects",
            Some(json!({
                "name": "web",
                "source": { "type": "image", "image": "ghcr.io/acme/app:1" },
                "internal_port": 8080,
                "server_id": a,
            })),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
        let project = Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap();
        let r = send(
            &state,
            &session,
            "POST",
            &format!("/api/projects/{project}/environments"),
            Some(json!({ "name": "staging", "server_id": a })),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
        let staging = Uuid::parse_str(r.json()["environment"]["id"].as_str().unwrap()).unwrap();
        let production: Uuid = sqlx::query_scalar(
            "SELECT id FROM environments WHERE project_id = $1 AND name = 'production'",
        )
        .bind(project)
        .fetch_one(&state.db)
        .await
        .unwrap();
        let mut l = Live {
            state,
            _pg: pg,
            owner,
            session,
            project,
            production,
            staging,
            a,
            b,
            rx_a,
            rx_b,
        };
        drain(&mut l.rx_a);
        drain(&mut l.rx_b);
        l
    }

    impl Live {
        /// Base creee sur `server` (transaction, comme l'API), sans envoi.
        async fn create_on(&self, server: Uuid, name: &str, engine: Engine, version: &str) -> Uuid {
            let mut tx = self.state.db.begin().await.unwrap();
            let id = store::create(
                &mut tx,
                &self.state.secrets,
                NewDatabase {
                    name,
                    engine,
                    version,
                    server,
                    storage_gb: 10,
                    auto_created: false,
                    actor: self.owner,
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            id
        }

        async fn create(&self, name: &str) -> Uuid {
            self.create_on(self.a, name, Engine::Postgresql, "17").await
        }

        /// Lien pose directement (l'API du lien vient avec la tache 12),
        /// avec sa variable geree.
        async fn link(&self, id: Uuid, environment: Uuid) {
            sqlx::query(
                "INSERT INTO database_links (database_id, environment_id, variable) \
                 VALUES ($1, $2, 'DATABASE_URL')",
            )
            .bind(id)
            .bind(environment)
            .execute(&self.state.db)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO project_variables (id, environment_id, key, secret, value_sealed, \
                                                updated_at, database_id) \
                 VALUES ($1, $2, 'DATABASE_URL', true, '\\x01', now(), $3)",
            )
            .bind(Uuid::new_v4())
            .bind(environment)
            .bind(id)
            .execute(&self.state.db)
            .await
            .unwrap();
        }

        async fn app_password(&self, id: Uuid) -> String {
            let mut conn = self.state.db.acquire().await.unwrap();
            let secrets = store::open_secrets(&mut conn, &self.state.secrets, id)
                .await
                .unwrap();
            secrets.app.to_string()
        }

        async fn state_of(&self, id: Uuid) -> (String, Option<String>) {
            sqlx::query_as("SELECT state, state_message FROM databases WHERE id = $1")
                .bind(id)
                .fetch_one(&self.state.db)
                .await
                .unwrap()
        }

        async fn says(&self, server: Uuid, msg: AgentToControl) {
            on_agent_message(&self.state, ServerId(server), msg).await;
        }

        async fn op_row(&self, op: Uuid) -> (Option<String>, Option<String>, bool) {
            sqlx::query_as(
                "SELECT outcome, message, finished_at IS NOT NULL FROM database_ops WHERE id = $1",
            )
            .bind(op)
            .fetch_one(&self.state.db)
            .await
            .unwrap()
        }

        async fn removals(&self, id: Uuid) -> Vec<Uuid> {
            sqlx::query_scalar("SELECT server_id FROM database_removals WHERE database_id = $1")
                .bind(id)
                .fetch_all(&self.state.db)
                .await
                .unwrap()
        }

        async fn audits(&self, action: &str) -> Vec<Value> {
            sqlx::query_scalar("SELECT detail FROM audit_events WHERE action = $1 ORDER BY at")
                .bind(action)
                .fetch_all(&self.state.db)
                .await
                .unwrap()
        }

        async fn count(&self, sql: &'static str) -> i64 {
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(&self.state.db)
                .await
                .unwrap()
        }
    }

    fn drain(rx: &mut Receiver<ControlToAgent>) -> Vec<ControlToAgent> {
        let mut out = Vec::new();
        while let Ok(m) = rx.try_recv() {
            if !matches!(m, ControlToAgent::RequestState) {
                out.push(m);
            }
        }
        out
    }

    fn ensures(orders: &[ControlToAgent]) -> Vec<&DatabaseSpec> {
        orders
            .iter()
            .filter_map(|o| match o {
                ControlToAgent::EnsureDatabase(spec) => Some(spec),
                _ => None,
            })
            .collect()
    }

    /// `DatabaseOp` recus : (operation, base, nouveau mot de passe).
    fn db_ops(orders: &[ControlToAgent]) -> Vec<(Uuid, Uuid, Option<String>)> {
        orders
            .iter()
            .filter_map(|o| match o {
                ControlToAgent::DatabaseOp {
                    op_id,
                    database_id,
                    op,
                } => Some((
                    *op_id,
                    database_id.0,
                    match op {
                        DatabaseOpKind::RotatePassword { password } => {
                            Some(password.expose().to_string())
                        }
                        DatabaseOpKind::Restart => None,
                    },
                )),
                _ => None,
            })
            .collect()
    }

    fn db_removals(orders: &[ControlToAgent]) -> Vec<Uuid> {
        orders
            .iter()
            .filter_map(|o| match o {
                ControlToAgent::RemoveDatabase { database_id } => Some(database_id.0),
                _ => None,
            })
            .collect()
    }

    fn status(id: Uuid, state: DatabaseState, replicas: Vec<ReplicaStatus>) -> AgentToControl {
        AgentToControl::DatabaseStatus(DatabaseStatus {
            database_id: DatabaseId(id),
            state,
            replicas,
            used_bytes: Some(4096),
            connections: Some(3),
        })
    }

    fn result(op: Uuid, id: Uuid, ok: bool) -> AgentToControl {
        AgentToControl::DatabaseOpResult {
            op_id: op,
            database_id: DatabaseId(id),
            ok,
            message: (!ok).then(|| proto::database_messages::PASSWORD_REFUSED.to_string()),
        }
    }

    #[tokio::test]
    async fn create_sends_ensure_to_the_database_server_only() {
        let mut l = live().await;
        let id = l.create("main").await;
        ops::push(&l.state, id).await.unwrap();
        let to_a = drain(&mut l.rx_a);
        let specs = ensures(&to_a);
        assert_eq!(specs.len(), 1, "{to_a:?}");
        let spec = specs[0];
        assert_eq!(spec.database_id, DatabaseId(id));
        assert_eq!(spec.engine, Engine::Postgresql);
        assert_eq!(spec.name, "main");
        assert!(spec.link.is_none() && spec.replicas.is_empty());
        assert!(valid_password(spec.app_password.expose()));
        assert!(valid_password(spec.admin_password.expose()));
        assert!(spec.app_password.expose() != spec.admin_password.expose());
        assert!(spec.replication_password.is_some());
        assert!(spec.app_password.expose() == l.app_password(id).await);
        assert!(
            ControlToAgent::EnsureDatabase(spec.clone())
                .validate()
                .is_ok()
        );
        assert!(ensures(&drain(&mut l.rx_b)).is_empty());

        // Lien et replicas dans l'etat voulu.
        l.link(id, l.production).await;
        ops::set_replicas(&l.state, id, 2, l.owner).await.unwrap();
        let to_a = drain(&mut l.rx_a);
        let spec = *ensures(&to_a).last().expect("etat voulu renvoye");
        let link = spec.link.expect("lien");
        assert_eq!(link.environment_id.0, l.production);
        assert_eq!(link.project_id.0, l.project);
        assert_eq!(spec.replicas, [1, 2]);
        ops::set_replicas(&l.state, id, 1, l.owner).await.unwrap();
        let to_a = drain(&mut l.rx_a);
        assert_eq!(ensures(&to_a).last().unwrap().replicas, [1]);
        let redis = l.create_on(l.a, "cache", Engine::Redis, "8").await;
        assert!(matches!(
            ops::set_replicas(&l.state, redis, 1, l.owner).await,
            Err(DbError::ReplicasUnsupported)
        ));
        assert!(matches!(
            ops::set_replicas(&l.state, id, 4, l.owner).await,
            Err(DbError::TooManyReplicas)
        ));

        // Base inconnue.
        assert!(matches!(
            ops::push(&l.state, Uuid::new_v4()).await,
            Err(DbError::NotFound)
        ));
    }

    #[tokio::test]
    async fn state_resends_ensures_before_pending_ops_and_removals() {
        let mut l = live().await;
        let gone = l.create("gone").await;
        ops::delete(&l.state, gone, l.owner).await.unwrap();
        let rotating = l.create("rotating").await;
        let op = ops::request_rotation(&l.state, rotating, l.owner)
            .await
            .unwrap();
        let other = l.create_on(l.a, "other", Engine::Redis, "8").await;
        let elsewhere = l.create_on(l.b, "elsewhere", Engine::Redis, "8").await;
        drain(&mut l.rx_a);
        drain(&mut l.rx_b);

        // Comme a chaque `State` de l'agent.
        l.says(l.a, AgentToControl::State(AgentState::default()))
            .await;
        let to_a = drain(&mut l.rx_a);
        let kinds: Vec<u8> = to_a
            .iter()
            .filter_map(|o| match o {
                ControlToAgent::DatabaseOp { .. } => Some(0),
                ControlToAgent::EnsureDatabase(_) => Some(1),
                ControlToAgent::RemoveDatabase { .. } => Some(2),
                _ => None,
            })
            .collect();
        // L'etat voulu (ancien mot de passe) avant la rotation (revue Q09, I2).
        assert_eq!(kinds, [1, 1, 0, 2], "{to_a:?}");
        assert_eq!(db_ops(&to_a)[0].0, op);
        let mut sent: Vec<Uuid> = ensures(&to_a).iter().map(|s| s.database_id.0).collect();
        sent.sort();
        let mut expected = vec![rotating, other];
        expected.sort();
        assert_eq!(sent, expected);
        assert_eq!(db_removals(&to_a), [gone]);
        assert!(!sent.contains(&elsewhere));
        assert!(drain(&mut l.rx_b).is_empty());
    }

    #[tokio::test]
    async fn status_or_result_from_another_server_is_ignored() {
        let mut l = live().await;
        let id = l.create("main").await;
        ops::set_replicas(&l.state, id, 1, l.owner).await.unwrap();
        let op = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        let old = l.app_password(id).await;

        // Venus de B : ignores.
        l.says(l.b, status(id, DatabaseState::Running, Vec::new()))
            .await;
        assert_eq!(l.state_of(id).await.0, "creating");
        l.says(l.b, result(op, id, true)).await;
        assert_eq!(l.op_row(op).await, (None, None, false));
        assert!(l.app_password(id).await == old);

        // Venu de A : pris ; un replica hors de l'etat voulu est ignore.
        l.says(
            l.a,
            status(
                id,
                DatabaseState::Running,
                vec![
                    ReplicaStatus {
                        index: 1,
                        state: DatabaseState::Running,
                    },
                    ReplicaStatus {
                        index: 7,
                        state: DatabaseState::Running,
                    },
                    ReplicaStatus {
                        index: 0,
                        state: DatabaseState::Running,
                    },
                ],
            ),
        )
        .await;
        assert_eq!(l.state_of(id).await, ("running".into(), None));
        let mut conn = l.state.db.acquire().await.unwrap();
        let found = store::get(&mut conn, id).await.unwrap().unwrap();
        assert_eq!(found.state, DbState::Running);
        assert_eq!((found.used_bytes, found.connections), (Some(4096), Some(3)));
        assert_eq!(found.replicas.len(), 1);
        assert_eq!(found.replicas[0].state, DbState::Running);
        l.says(
            l.a,
            status(
                id,
                DatabaseState::Failed {
                    message: proto::database_messages::START_FAILED.into(),
                },
                Vec::new(),
            ),
        )
        .await;
        let start_failed = Some(proto::database_messages::START_FAILED.to_owned());
        assert_eq!(
            l.state_of(id).await,
            ("failed".into(), start_failed.clone())
        );
        // Texte libre de l'agent : jamais garde (revue Q18a, M3).
        l.says(
            l.a,
            status(
                id,
                DatabaseState::Failed {
                    message: "Texte libre hors de la liste fixe.".into(),
                },
                vec![ReplicaStatus {
                    index: 1,
                    state: DatabaseState::Failed {
                        message: "FATAL: role \"replicator\"".into(),
                    },
                }],
            ),
        )
        .await;
        assert_eq!(
            l.state_of(id).await,
            ("failed".into(), Some(ops::UNKNOWN_FAILURE.into()))
        );
        let replica: Option<String> = sqlx::query_scalar(
            "SELECT state_message FROM database_replicas WHERE database_id = $1",
        )
        .bind(id)
        .fetch_one(&l.state.db)
        .await
        .unwrap();
        assert_eq!(replica.as_deref(), Some(ops::UNKNOWN_FAILURE));
        l.says(
            l.a,
            status(
                id,
                DatabaseState::Failed {
                    message: proto::database_messages::START_FAILED.into(),
                },
                Vec::new(),
            ),
        )
        .await;
        assert_eq!(l.state_of(id).await, ("failed".into(), start_failed));
        // Rapport d'une base inconnue : ignore, rien ne change ni ne part.
        l.says(
            l.a,
            status(Uuid::new_v4(), DatabaseState::Running, Vec::new()),
        )
        .await;
        assert_eq!(
            l.state_of(id).await,
            (
                "failed".into(),
                Some(proto::database_messages::START_FAILED.into())
            )
        );
        assert_eq!(l.count("SELECT count(*) FROM databases").await, 1);
        assert!(drain(&mut l.rx_b).is_empty());

        // Retrait accuse par B : la ligne de A reste.
        ops::delete(&l.state, id, l.owner).await.unwrap();
        l.says(
            l.b,
            AgentToControl::DatabaseRemoved {
                database_id: DatabaseId(id),
            },
        )
        .await;
        assert_eq!(l.removals(id).await, [l.a]);
    }

    #[tokio::test]
    async fn rotation_is_adopted_only_on_ack() {
        let mut l = live().await;
        let id = l.create("main").await;
        let old = l.app_password(id).await;
        let op = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        let sent = db_ops(&drain(&mut l.rx_a));
        assert_eq!(sent.len(), 1);
        let (sent_op, sent_db, new) = sent.into_iter().next().unwrap();
        assert_eq!((sent_op, sent_db), (op, id));
        let new = new.expect("nouveau mot de passe");
        assert!(valid_password(&new) && new != old);
        // Pas encore accuse : l'ancien reste.
        assert!(l.app_password(id).await == old);
        let mut conn = l.state.db.acquire().await.unwrap();
        let found = store::get(&mut conn, id).await.unwrap().unwrap();
        assert_eq!(found.pending_op.map(|p| p.id), Some(op));
        drop(conn);

        l.says(l.a, result(op, id, true)).await;
        assert!(l.app_password(id).await == new);
        assert_eq!(l.op_row(op).await, (Some("done".into()), None, true));
        // L'etat voulu repart aussitot avec le nouveau mot de passe (revue
        // Q09, I2).
        let to_a = drain(&mut l.rx_a);
        let specs = ensures(&to_a);
        assert_eq!(specs.len(), 1);
        assert!(specs[0].app_password.expose() == new);
        // Accuse rejoue : rien ne change.
        l.says(l.a, result(op, id, true)).await;
        assert!(l.app_password(id).await == new);
        let audit = l.audits("database.rotate.result").await;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["ok"], true);
        assert_eq!(audit[0]["database_id"], id.to_string());
        let shown = audit[0].to_string();
        assert!(!shown.contains(&new) && !shown.contains(&old));
        // Plus rien en attente : aucune operation renvoyee.
        ops::send_all(&l.state, l.a).await.unwrap();
        assert!(db_ops(&drain(&mut l.rx_a)).is_empty());
    }

    #[tokio::test]
    async fn ensure_and_delete_are_ordered_by_the_row_lock() {
        let mut l = live().await;
        let id = l.create("main").await;

        // Un etat voulu en cours d'envoi (verrou partage de la ligne) : la
        // suppression l'attend, son retrait part apres lui (revue Q09, I1).
        let mut held = l.state.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM databases WHERE id = $1 FOR SHARE")
            .bind(id)
            .execute(&mut *held)
            .await
            .unwrap();
        let state = l.state.clone();
        let owner = l.owner;
        let deleting = tokio::spawn(async move { ops::delete(&state, id, owner).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!deleting.is_finished(), "suppression en attente du verrou");
        assert!(db_removals(&drain(&mut l.rx_a)).is_empty());
        held.commit().await.unwrap();
        deleting.await.unwrap().unwrap();
        assert_eq!(db_removals(&drain(&mut l.rx_a)), [id]);

        // Une suppression en cours (verrou exclusif) : l'etat voulu l'attend,
        // puis ne trouve plus la base et ne part pas.
        let id = l.create("second").await;
        let mut deleting = l.state.db.begin().await.unwrap();
        store::lock(&mut deleting, id).await.unwrap().unwrap();
        let state = l.state.clone();
        let pushing = tokio::spawn(async move { ops::push(&state, id).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!pushing.is_finished(), "envoi en attente du verrou");
        sqlx::query("DELETE FROM databases WHERE id = $1")
            .bind(id)
            .execute(&mut *deleting)
            .await
            .unwrap();
        deleting.commit().await.unwrap();
        assert!(matches!(pushing.await.unwrap(), Err(DbError::NotFound)));
        assert!(ensures(&drain(&mut l.rx_a)).is_empty());
    }

    #[tokio::test]
    async fn unreadable_pending_op_is_closed_as_failed() {
        let mut l = live().await;
        let id = l.create("main").await;
        let op = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        drain(&mut l.rx_a);
        // Scelle qui ne s'ouvre plus (cle changee, ligne abimee).
        sqlx::query("UPDATE database_ops SET password_sealed = '\\x00' WHERE id = $1")
            .bind(op)
            .execute(&l.state.db)
            .await
            .unwrap();
        ops::send_all(&l.state, l.a).await.unwrap();
        assert!(db_ops(&drain(&mut l.rx_a)).is_empty());
        let (outcome, message, finished) = l.op_row(op).await;
        assert_eq!(outcome.as_deref(), Some("failed"));
        assert!(finished);
        assert!(message.is_some_and(|m| m.contains("illisible")));
        // Plus en attente : une nouvelle rotation est possible.
        ops::request_rotation(&l.state, id, l.owner).await.unwrap();
    }

    #[tokio::test]
    async fn adopted_rotation_queues_one_redeploy_of_the_linked_environment() {
        let mut l = live().await;
        let id = l.create("main").await;
        l.link(id, l.production).await;
        async fn queued(db: &sqlx::PgPool, env: Uuid) -> Vec<Option<Uuid>> {
            sqlx::query_scalar(
                "SELECT created_by FROM deployments WHERE environment_id = $1 \
                 AND trigger = 'manual' AND status = 'queued'",
            )
            .bind(env)
            .fetch_all(db)
            .await
            .unwrap()
        }
        let manual = |env| queued(&l.state.db, env);
        let before = manual(l.production).await.len();
        let (rotator, _) = login(&l.state, "admin").await;
        let op = ops::request_rotation(&l.state, id, rotator).await.unwrap();
        l.says(l.a, result(op, id, true)).await;
        let queued = manual(l.production).await;
        assert_eq!(queued.len(), before + 1);
        assert!(queued.contains(&Some(rotator)), "auteur de la rotation");
        assert!(
            manual(l.staging).await.is_empty(),
            "seul l'environnement lie"
        );

        // Une seconde rotation : le deploiement en file lira la nouvelle
        // valeur, aucun autre n'est ajoute.
        let op = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        l.says(l.a, result(op, id, true)).await;
        assert_eq!(manual(l.production).await.len(), before + 1);
        drain(&mut l.rx_a);
    }

    #[tokio::test]
    async fn failed_rotation_keeps_the_old_password() {
        let mut l = live().await;
        let id = l.create("main").await;
        let old = l.app_password(id).await;
        let op = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        drain(&mut l.rx_a);
        l.says(l.a, result(op, id, false)).await;
        assert!(l.app_password(id).await == old);
        // Rien d'adopte : aucun etat voulu ne repart.
        assert!(ensures(&drain(&mut l.rx_a)).is_empty());
        let (outcome, message, finished) = l.op_row(op).await;
        assert_eq!(outcome.as_deref(), Some("failed"));
        assert!(finished);
        assert!(message.is_some());
        let audit = l.audits("database.rotate.result").await;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["ok"], false);
        // Une nouvelle rotation est de nouveau possible.
        ops::request_rotation(&l.state, id, l.owner).await.unwrap();
    }

    #[tokio::test]
    async fn pending_rotation_is_resent_with_the_same_op_id() {
        let mut l = live().await;
        let id = l.create("main").await;
        let op = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        let first = db_ops(&drain(&mut l.rx_a));
        for _ in 0..2 {
            ops::send_all(&l.state, l.a).await.unwrap();
            let again = db_ops(&drain(&mut l.rx_a));
            assert_eq!(again.len(), 1);
            assert_eq!((again[0].0, again[0].1), (op, id));
            assert!(again[0].2 == first[0].2, "meme mot de passe renvoye");
        }
        // Agent absent : l'operation attend, puis part a la reconnexion.
        l.state.agents.disconnect(ServerId(l.a));
        ops::send_all(&l.state, l.a).await.unwrap();
        let mut rx = l.state.agents.attach_channel(ServerId(l.a));
        l.says(l.a, AgentToControl::State(AgentState::default()))
            .await;
        let again = db_ops(&drain(&mut rx));
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].0, op);
    }

    #[tokio::test]
    async fn second_rotation_while_pending_is_refused() {
        let l = live().await;
        let id = l.create("main").await;
        ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        assert!(matches!(
            ops::request_rotation(&l.state, id, l.owner).await,
            Err(DbError::OpPending)
        ));
        assert!(matches!(
            ops::request_restart(&l.state, id, l.owner).await,
            Err(DbError::OpPending)
        ));
        assert!(matches!(
            ops::request_rotation(&l.state, Uuid::new_v4(), l.owner).await,
            Err(DbError::NotFound)
        ));
        assert_eq!(
            l.count("SELECT count(*) FROM database_ops WHERE finished_at IS NULL")
                .await,
            1
        );
    }

    #[tokio::test]
    async fn restart_is_sent_and_closed_on_ack() {
        let mut l = live().await;
        let id = l.create("main").await;
        let op = ops::request_restart(&l.state, id, l.owner).await.unwrap();
        let sent = db_ops(&drain(&mut l.rx_a));
        assert_eq!(sent, [(op, id, None)]);
        l.says(l.a, result(op, id, true)).await;
        assert_eq!(l.op_row(op).await, (Some("done".into()), None, true));
    }

    /// Envois de l'operation `op` : (nombre, secondes entre le dernier envoi
    /// et le renvoi du).
    async fn sends(l: &Live, op: Uuid) -> (i32, Option<f64>) {
        sqlx::query_as(
            "SELECT attempts, extract(epoch FROM next_attempt_at - last_sent_at)::float8 \
             FROM database_ops WHERE id = $1",
        )
        .bind(op)
        .fetch_one(&l.state.db)
        .await
        .unwrap()
    }

    /// Renvoi de `op` du des maintenant.
    async fn due_now(l: &Live, op: Uuid) {
        sqlx::query(
            "UPDATE database_ops SET next_attempt_at = now() - interval '1 hour' WHERE id = $1",
        )
        .bind(op)
        .execute(&l.state.db)
        .await
        .unwrap();
    }

    async fn requested_ago(l: &Live, op: Uuid, hours: i32) {
        sqlx::query(
            "UPDATE database_ops SET requested_at = now() - make_interval(hours => $2) \
             WHERE id = $1",
        )
        .bind(op)
        .bind(hours)
        .execute(&l.state.db)
        .await
        .unwrap();
    }

    /// Suivi Q07 I3 : sans accuse, l'operation repart avec le meme `op_id`
    /// apres 1, 2, 5, 10 puis 30 min (le dernier delai se repete), seulement
    /// quand l'agent de sa base est connecte.
    #[tokio::test]
    async fn unacknowledged_op_is_resent_with_growing_delays() {
        let mut l = live().await;
        let id = l.create("main").await;
        let op = ops::request_restart(&l.state, id, l.owner).await.unwrap();
        assert_eq!(db_ops(&drain(&mut l.rx_a)), [(op, id, None)]);
        assert_eq!(sends(&l, op).await, (1, Some(60.0)));
        // Pas encore du : rien ne repart.
        assert_eq!(
            ops::sweep_ops(&l.state).await.unwrap(),
            ops::SweepReport::default()
        );
        assert!(db_ops(&drain(&mut l.rx_a)).is_empty());
        for (n, delay) in [(2, 120.0), (3, 300.0), (4, 600.0), (5, 1800.0), (6, 1800.0)] {
            due_now(&l, op).await;
            let r = ops::sweep_ops(&l.state).await.unwrap();
            assert_eq!(
                r,
                ops::SweepReport {
                    expired: 0,
                    resent: 1
                }
            );
            assert_eq!(db_ops(&drain(&mut l.rx_a)), [(op, id, None)]);
            assert_eq!(sends(&l, op).await, (n, Some(delay)));
        }
        // Une rotation repart avec son mot de passe scelle, inchange.
        let other = l.create("other").await;
        let rot = ops::request_rotation(&l.state, other, l.owner)
            .await
            .unwrap();
        let first = db_ops(&drain(&mut l.rx_a));
        due_now(&l, rot).await;
        ops::sweep_ops(&l.state).await.unwrap();
        let again: Vec<_> = db_ops(&drain(&mut l.rx_a))
            .into_iter()
            .filter(|o| o.0 == rot)
            .collect();
        assert_eq!(again.len(), 1);
        assert!(again[0].2 == first[0].2, "meme mot de passe renvoye");
        // Agent hors ligne : rien ne part, rien n'est compte.
        l.state.agents.disconnect(ServerId(l.a));
        due_now(&l, op).await;
        assert_eq!(ops::sweep_ops(&l.state).await.unwrap().resent, 0);
        assert_eq!(sends(&l, op).await.0, 6);
        assert_eq!(
            l.count("SELECT count(*) FROM database_ops WHERE finished_at IS NULL")
                .await,
            2
        );
    }

    /// Suivi Q07 I3 : 24 h sans accuse, l'operation est close en echec avec
    /// l'audit de son resultat ; l'ancien mot de passe reste, un accuse
    /// tardif est ignore et les changements de la base sont de nouveau
    /// permis (D15).
    #[tokio::test]
    async fn op_without_ack_is_closed_after_24_hours() {
        let mut l = live().await;
        let id = l.create("main").await;
        let old = l.app_password(id).await;
        let op = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        drain(&mut l.rx_a);
        requested_ago(&l, op, 23).await;
        assert_eq!(ops::sweep_ops(&l.state).await.unwrap().expired, 0);
        assert_eq!(l.op_row(op).await, (None, None, false));

        requested_ago(&l, op, 25).await;
        let r = ops::sweep_ops(&l.state).await.unwrap();
        assert_eq!(r.expired, 1);
        assert_eq!(r.resent, 0, "une operation close ne repart pas");
        assert_eq!(
            l.op_row(op).await,
            (
                Some("failed".into()),
                Some(ops::OP_EXPIRED_ROTATION.into()),
                true
            )
        );
        let audit = l.audits("database.rotate.result").await;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["ok"], false);
        assert_eq!(audit[0]["reason"], "no_ack");
        assert_eq!(audit[0]["op_id"], json!(op));
        assert_eq!(audit[0]["requested_by"], json!(l.owner));
        assert!(l.app_password(id).await == old);
        assert!(db_ops(&drain(&mut l.rx_a)).is_empty());

        // Accuse tardif : ignore, rien n'est adopte.
        l.says(l.a, result(op, id, true)).await;
        assert!(l.app_password(id).await == old);
        assert_eq!(l.audits("database.rotate.result").await.len(), 1);
        // D15 libere.
        ops::set_replicas(&l.state, id, 1, l.owner).await.unwrap();
        ops::request_rotation(&l.state, id, l.owner).await.unwrap();

        // Un redemarrage sans accuse est clos de meme.
        let other = l.create("other").await;
        let restart = ops::request_restart(&l.state, other, l.owner)
            .await
            .unwrap();
        requested_ago(&l, restart, 25).await;
        assert_eq!(ops::sweep_ops(&l.state).await.unwrap().expired, 1);
        assert_eq!(
            l.op_row(restart).await,
            (Some("failed".into()), Some(ops::OP_EXPIRED.into()), true)
        );
        let audit = l.audits("database.restart.result").await;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["ok"], false);
        assert_eq!(audit[0]["database_id"], json!(other));
    }

    /// « Relancer » : meme `op_id` tout de suite, un envoi de plus ; refus
    /// sans operation, trop tot apres un envoi, agent hors ligne.
    #[tokio::test]
    async fn retry_sends_the_pending_op_now() {
        let mut l = live().await;
        let id = l.create("main").await;
        assert!(matches!(
            ops::retry_op(&l.state, id, l.owner).await,
            Err(DbError::NoPendingOp)
        ));
        let op = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        let first = db_ops(&drain(&mut l.rx_a));
        assert!(matches!(
            ops::retry_op(&l.state, id, l.owner).await,
            Err(DbError::RetryTooSoon)
        ));
        let back = "UPDATE database_ops SET last_sent_at = last_sent_at - interval '1 minute'";
        sqlx::query(back).execute(&l.state.db).await.unwrap();
        assert_eq!(ops::retry_op(&l.state, id, l.owner).await.unwrap(), op);
        let again = db_ops(&drain(&mut l.rx_a));
        assert_eq!(again.len(), 1);
        assert_eq!((again[0].0, again[0].1), (op, id));
        assert!(again[0].2 == first[0].2, "meme mot de passe renvoye");
        assert_eq!(sends(&l, op).await, (2, Some(120.0)));
        let audit = l.audits("database.op.retry").await;
        assert_eq!(audit.len(), 1);
        let password = again[0].2.clone().unwrap();
        assert!(!audit[0].to_string().contains(password.as_str()));

        sqlx::query(back).execute(&l.state.db).await.unwrap();
        l.state.agents.disconnect(ServerId(l.a));
        assert!(matches!(
            ops::retry_op(&l.state, id, l.owner).await,
            Err(DbError::AgentOffline)
        ));
        // Revue Q18a, M7 : refuse, rien n'est audite ni compte.
        assert_eq!(l.audits("database.op.retry").await.len(), 1);
        assert_eq!(sends(&l, op).await.0, 2);
        // Revue Q18a, M6 : agent connecte mais trop ancien.
        let _old_agent = l.state.agents.attach_channel_as(ServerId(l.a), 7, None);
        assert!(matches!(
            ops::retry_op(&l.state, id, l.owner).await,
            Err(DbError::AgentOutdated)
        ));
        assert_eq!(l.audits("database.op.retry").await.len(), 1);
        assert!(matches!(
            ops::retry_op(&l.state, Uuid::new_v4(), l.owner).await,
            Err(DbError::NotFound)
        ));
    }

    /// Revue Q18a, M1 : deux relances simultanees, une seule part (borne de
    /// 30 s posee dans la transaction de la relance).
    #[tokio::test]
    async fn concurrent_retries_send_once() {
        let mut l = live().await;
        let id = l.create("main").await;
        let op = ops::request_restart(&l.state, id, l.owner).await.unwrap();
        drain(&mut l.rx_a);
        sqlx::query("UPDATE database_ops SET last_sent_at = last_sent_at - interval '1 minute'")
            .execute(&l.state.db)
            .await
            .unwrap();
        let (a, b) = tokio::join!(
            ops::retry_op(&l.state, id, l.owner),
            ops::retry_op(&l.state, id, l.owner)
        );
        let ok = [&a, &b].iter().filter(|r| r.is_ok()).count();
        assert_eq!(ok, 1, "{a:?} {b:?}");
        assert!(
            [&a, &b]
                .iter()
                .any(|r| matches!(r, Err(DbError::RetryTooSoon)))
        );
        assert_eq!(db_ops(&drain(&mut l.rx_a)), [(op, id, None)]);
        assert_eq!(sends(&l, op).await.0, 2);
        assert_eq!(l.audits("database.op.retry").await.len(), 1);
    }

    /// Revue Q18a, I1 : une operation lue par le balayage, puis accusee et
    /// suivie d'une rotation plus recente, ne repart pas (l'agent
    /// remettrait l'ancien mot de passe).
    #[tokio::test]
    async fn closed_op_is_not_resent_after_a_newer_one() {
        let mut l = live().await;
        let id = l.create("main").await;
        let first = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        drain(&mut l.rx_a);
        due_now(&l, first).await;
        let due = ops::due_ops(&l.state).await.unwrap();
        assert_eq!(
            due.iter().map(ops::DueOp::op_id).collect::<Vec<_>>(),
            [first]
        );

        // Entre la lecture et l'envoi : accuse, puis nouvelle rotation.
        l.says(l.a, result(first, id, true)).await;
        let second = ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        let sent = db_ops(&drain(&mut l.rx_a));
        assert_eq!(sent.iter().map(|o| o.0).collect::<Vec<_>>(), [second]);

        for d in due {
            assert!(!ops::resend_due(&l.state, d).await.unwrap());
        }
        assert!(
            db_ops(&drain(&mut l.rx_a)).is_empty(),
            "l'ancienne rotation ne repart pas"
        );
        assert_eq!(sends(&l, first).await.0, 1);
        assert_eq!(sends(&l, second).await.0, 1);
        assert_eq!(l.op_row(second).await, (None, None, false));
    }

    /// Revue Q18a, M7 : une relance qui ne peut pas repartir (ordre hors
    /// limites) clot l'operation en echec et le dit ([`DbError::OpAbandoned`]).
    #[tokio::test]
    async fn retry_of_an_invalid_op_closes_it() {
        let mut l = live().await;
        let id = l.create("main").await;
        let op = Uuid::new_v4();
        let bad = format!("{}!", Uuid::new_v4().simple());
        let sealed = l
            .state
            .secrets
            .seal_bound(
                &control_plane::secrets::labels::database_op_password(op),
                bad.as_bytes(),
            )
            .unwrap();
        sqlx::query(
            "INSERT INTO database_ops (id, database_id, kind, password_sealed, requested_by) \
             VALUES ($1, $2, 'rotate', $3, $4)",
        )
        .bind(op)
        .bind(id)
        .bind(sealed)
        .bind(l.owner)
        .execute(&l.state.db)
        .await
        .unwrap();
        assert!(matches!(
            ops::retry_op(&l.state, id, l.owner).await,
            Err(DbError::OpAbandoned)
        ));
        assert!(db_ops(&drain(&mut l.rx_a)).is_empty());
        assert_eq!(l.op_row(op).await.0.as_deref(), Some("failed"));
        assert!(l.audits("database.op.retry").await.is_empty());
        let audit = l.audits("database.rotate.result").await;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["reason"], "invalid_op");
    }

    /// Revue Q11, M4 : une operation hors des limites du protocole n'est
    /// jamais envoyee ; elle est close en echec avec l'audit de son
    /// resultat.
    #[tokio::test]
    async fn invalid_op_is_closed_with_its_result_audit() {
        let mut l = live().await;
        let id = l.create("main").await;
        let op = Uuid::new_v4();
        // Mot de passe hors forme (`valid_password`), tire a l'execution.
        let bad = format!("{}!", Uuid::new_v4().simple());
        let sealed = l
            .state
            .secrets
            .seal_bound(
                &control_plane::secrets::labels::database_op_password(op),
                bad.as_bytes(),
            )
            .unwrap();
        sqlx::query(
            "INSERT INTO database_ops (id, database_id, kind, password_sealed, requested_by) \
             VALUES ($1, $2, 'rotate', $3, $4)",
        )
        .bind(op)
        .bind(id)
        .bind(sealed)
        .bind(l.owner)
        .execute(&l.state.db)
        .await
        .unwrap();
        ops::send_all(&l.state, l.a).await.unwrap();
        assert!(db_ops(&drain(&mut l.rx_a)).is_empty());
        let (outcome, message, finished) = l.op_row(op).await;
        assert_eq!(outcome.as_deref(), Some("failed"));
        assert!(finished);
        assert!(message.is_some_and(|m| m.contains("hors des limites")));
        let audit = l.audits("database.rotate.result").await;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["ok"], false);
        assert_eq!(audit[0]["reason"], "invalid_op");
        assert!(!audit[0].to_string().contains(bad.as_str()));
    }

    /// Revue Q13, M4 : un message d'echec hors de la liste fixe n'est pas
    /// repris dans l'issue de l'operation.
    #[tokio::test]
    async fn unknown_op_message_is_replaced_by_a_fixed_text() {
        let mut l = live().await;
        let id = l.create("main").await;
        let op = ops::request_restart(&l.state, id, l.owner).await.unwrap();
        drain(&mut l.rx_a);
        l.says(
            l.a,
            AgentToControl::DatabaseOpResult {
                op_id: op,
                database_id: DatabaseId(id),
                ok: false,
                message: Some("sortie du moteur : ERROR role".into()),
            },
        )
        .await;
        let (outcome, message, _) = l.op_row(op).await;
        assert_eq!(outcome.as_deref(), Some("failed"));
        assert_eq!(
            message.as_deref(),
            Some("L'agent n'a pas pu appliquer l'opération.")
        );
        let audit = l.audits("database.restart.result").await;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["ok"], false);
    }

    #[tokio::test]
    async fn spec_change_is_refused_while_rotation_pending() {
        let l = live().await;
        let id = l.create("main").await;
        l.link(id, l.staging).await;
        ops::request_rotation(&l.state, id, l.owner).await.unwrap();
        assert!(matches!(
            ops::set_replicas(&l.state, id, 1, l.owner).await,
            Err(DbError::OpPending)
        ));
        assert!(matches!(
            ops::update_image(&l.state, id, l.owner).await,
            Err(DbError::OpPending)
        ));
        let mut tx = l.state.db.begin().await.unwrap();
        store::lock(&mut tx, id).await.unwrap().unwrap();
        assert!(matches!(
            store::set_storage(&mut tx, id, 20).await,
            Err(DbError::OpPending)
        ));
        tx.rollback().await.unwrap();
        // Suppression de l'environnement lie : refusee, precontrole compris.
        assert!(matches!(
            envs::check(&l.state, l.staging, envs::Op::Delete).await,
            Err(EnvError::OpPending)
        ));
        assert!(matches!(
            envs::delete(&l.state, l.staging, false, l.owner).await,
            Err(EnvError::OpPending)
        ));
        let r = send(
            &l.state,
            &l.session,
            "DELETE",
            &format!("/api/projects/{}/environments/staging", l.project),
            Some(json!({ "password": PASSWORD.as_str() })),
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "op_pending");
    }

    #[tokio::test]
    async fn update_image_pushes_the_catalog_image() {
        let mut l = live().await;
        let id = l.create("main").await;
        sqlx::query("UPDATE databases SET image = $2 WHERE id = $1")
            .bind(id)
            .bind(format!("postgres:17.0@sha256:{}", "ab".repeat(32)))
            .execute(&l.state.db)
            .await
            .unwrap();
        ops::update_image(&l.state, id, l.owner).await.unwrap();
        let to_a = drain(&mut l.rx_a);
        let spec = ensures(&to_a).pop().expect("etat voulu");
        assert_eq!(
            Some(spec.image.0.as_str()),
            shared::databases::image_for(Engine::Postgresql, "17")
        );
    }

    #[tokio::test]
    async fn delete_is_resent_until_acknowledged() {
        let mut l = live().await;
        let id = l.create("main").await;
        ops::delete(&l.state, id, l.owner).await.unwrap();
        assert_eq!(db_removals(&drain(&mut l.rx_a)), [id]);
        assert_eq!(
            l.count("SELECT count(*) FROM databases").await,
            0,
            "ligne supprimee"
        );
        assert_eq!(l.removals(id).await, [l.a]);
        let audit = l.audits("database.delete").await;
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["name"], "main");
        for _ in 0..2 {
            ops::send_all(&l.state, l.a).await.unwrap();
            assert_eq!(db_removals(&drain(&mut l.rx_a)), [id]);
        }
        l.says(
            l.a,
            AgentToControl::DatabaseRemoved {
                database_id: DatabaseId(id),
            },
        )
        .await;
        assert!(l.removals(id).await.is_empty());
        ops::send_all(&l.state, l.a).await.unwrap();
        assert!(db_removals(&drain(&mut l.rx_a)).is_empty());
        assert!(matches!(
            ops::delete(&l.state, id, l.owner).await,
            Err(DbError::NotFound)
        ));
    }

    #[tokio::test]
    async fn delete_marks_the_linked_environment_pending() {
        let l = live().await;
        let id = l.create("main").await;
        l.link(id, l.staging).await;
        sqlx::query("UPDATE environments SET variables_changed_at = NULL WHERE id = $1")
            .bind(l.staging)
            .execute(&l.state.db)
            .await
            .unwrap();
        ops::delete(&l.state, id, l.owner).await.unwrap();
        let changed: bool = sqlx::query_scalar(
            "SELECT variables_changed_at IS NOT NULL FROM environments WHERE id = $1",
        )
        .bind(l.staging)
        .fetch_one(&l.state.db)
        .await
        .unwrap();
        assert!(changed, "environnement lie a appliquer");
        assert_eq!(
            l.count("SELECT count(*) FROM project_variables WHERE key = 'DATABASE_URL'")
                .await,
            0
        );
        let audit = l.audits("database.delete").await;
        assert_eq!(audit[0]["environment_id"], l.staging.to_string());
    }

    #[tokio::test]
    async fn deleting_the_environment_pushes_the_unlinked_spec() {
        let mut l = live().await;
        let id = l.create("main").await;
        l.link(id, l.staging).await;
        drain(&mut l.rx_a);
        envs::delete(&l.state, l.staging, false, l.owner)
            .await
            .unwrap();
        let to_a = drain(&mut l.rx_a);
        let specs = ensures(&to_a);
        assert_eq!(specs.len(), 1, "{to_a:?}");
        assert_eq!(specs[0].database_id.0, id);
        assert!(specs[0].link.is_none(), "etat voulu sans lien");
        let mut conn = l.state.db.acquire().await.unwrap();
        let kept = store::get(&mut conn, id)
            .await
            .unwrap()
            .expect("base gardee");
        assert!(kept.link.is_none());
    }

    #[tokio::test]
    async fn deleting_the_project_pushes_the_unlinked_spec() {
        let mut l = live().await;
        let id = l.create("main").await;
        let other = l.create("other").await;
        l.link(id, l.production).await;
        l.link(other, l.staging).await;
        drain(&mut l.rx_a);
        let r = send(
            &l.state,
            &l.session,
            "DELETE",
            &format!("/api/projects/{}", l.project),
            None,
        )
        .await;
        assert_eq!(r.status, 204, "{}", r.raw);
        let to_a = drain(&mut l.rx_a);
        let mut sent: Vec<Uuid> = ensures(&to_a)
            .iter()
            .inspect(|s| assert!(s.link.is_none()))
            .map(|s| s.database_id.0)
            .collect();
        sent.sort();
        let mut expected = vec![id, other];
        expected.sort();
        assert_eq!(sent, expected);
        assert_eq!(l.count("SELECT count(*) FROM databases").await, 2);
        assert_eq!(l.count("SELECT count(*) FROM database_links").await, 0);
    }

    #[tokio::test]
    async fn agent_downgraded_below_v8_fails_its_databases() {
        let mut l = live().await;
        let id = l.create("main").await;
        let running = l.create("running").await;
        sqlx::query("UPDATE databases SET state = 'running' WHERE id = $1")
            .bind(running)
            .execute(&l.state.db)
            .await
            .unwrap();
        let mut rx = l.state.agents.attach_channel_as(ServerId(l.a), 7, None);
        drain(&mut l.rx_a);
        l.says(l.a, AgentToControl::State(AgentState::default()))
            .await;
        for db in [id, running] {
            assert_eq!(
                l.state_of(db).await,
                ("failed".into(), Some(ops::AGENT_OUTDATED.into()))
            );
        }
        assert!(ops::AGENT_OUTDATED.starts_with("Agent trop ancien"));
        let orders = drain(&mut rx);
        assert!(ensures(&orders).is_empty() && db_ops(&orders).is_empty());
        // Un envoi direct echoue de meme, sans rien envoyer.
        sqlx::query("UPDATE databases SET state = 'creating', state_message = NULL")
            .execute(&l.state.db)
            .await
            .unwrap();
        ops::push(&l.state, id).await.unwrap();
        assert_eq!(l.state_of(id).await.0, "failed");
        assert!(ensures(&drain(&mut rx)).is_empty());
    }

    #[tokio::test]
    async fn invalid_spec_is_not_sent_and_fails_the_database() {
        let mut l = live().await;
        let id = l.create("main").await;
        // Forme refusee sur le fil (`--`), acceptee par la contrainte SQL.
        sqlx::query("UPDATE databases SET name = 'ma--in' WHERE id = $1")
            .bind(id)
            .execute(&l.state.db)
            .await
            .unwrap();
        ops::push(&l.state, id).await.unwrap();
        assert!(ensures(&drain(&mut l.rx_a)).is_empty());
        assert_eq!(
            l.state_of(id).await,
            ("failed".into(), Some(ops::INVALID_SPEC.into()))
        );
    }

    #[tokio::test]
    async fn revoke_is_refused_while_databases_are_placed() {
        let l = live().await;
        // B ne porte aucun environnement, seulement une base.
        l.create_on(l.b, "cache", Engine::Redis, "8").await;
        let r = send(
            &l.state,
            &l.session,
            "DELETE",
            &format!("/api/servers/{}", l.b),
            Some(json!({ "password": PASSWORD.as_str() })),
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "server_has_databases");
        assert!(r.raw.contains("cache"), "{}", r.raw);
        let err = control_plane::cli::admin::revoke_agent(&l.state.db, ServerId(l.b))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("cache"), "{err}");
        assert_eq!(
            l.count("SELECT count(*) FROM servers WHERE revoked_at IS NOT NULL")
                .await,
            0
        );
    }

    #[tokio::test]
    async fn move_of_a_linked_environment_is_refused() {
        let l = live().await;
        let id = l.create("main").await;
        l.link(id, l.staging).await;
        assert!(matches!(
            envs::start_move(&l.state, l.staging, l.b, l.owner).await,
            Err(EnvError::EnvironmentHasDatabase)
        ));
        let r = send(
            &l.state,
            &l.session,
            "POST",
            &format!("/api/projects/{}/environments/staging/move", l.project),
            Some(json!({ "server_id": l.b, "password": PASSWORD.as_str() })),
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "environment_has_database");
    }

    #[tokio::test]
    async fn organization_deletion_removes_databases() {
        let mut l = live().await;
        sqlx::query(
            "INSERT INTO instance (id, name, slug, timezone, language) \
             VALUES ($1, 'Acme', 'acme', 'Europe/Zurich', 'fr')",
        )
        .bind(Uuid::new_v4())
        .execute(&l.state.db)
        .await
        .unwrap();
        let linked = l.create("main").await;
        l.link(linked, l.production).await;
        let alone = l.create_on(l.b, "cache", Engine::Redis, "8").await;
        drain(&mut l.rx_a);
        drain(&mut l.rx_b);
        let r = send(
            &l.state,
            &l.session,
            "DELETE",
            "/api/organization",
            Some(json!({ "password": PASSWORD.as_str(), "confirm": "SUPPRIMER" })),
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.raw);
        assert_eq!(l.count("SELECT count(*) FROM databases").await, 0);
        let to_a = drain(&mut l.rx_a);
        assert!(db_removals(&to_a).contains(&linked));
        // Aucun etat voulu sans lien pour une base qui va etre supprimee
        // (revue Q09, I1).
        assert!(ensures(&to_a).is_empty(), "{to_a:?}");
        assert_eq!(db_removals(&drain(&mut l.rx_b)), [alone]);
        assert_eq!(l.removals(linked).await, [l.a]);
        assert_eq!(l.removals(alone).await, [l.b]);
        assert_eq!(l.audits("database.delete").await.len(), 2);
    }

    // --- Suivis de la revue Q12 (tache 13) --------------------------------

    /// M1 : un lien pose pendant la suppression du projet (transaction pas
    /// encore validee) n'est jamais efface par la cascade sans que l'etat
    /// voulu, sans lien, parte a l'agent.
    #[tokio::test]
    async fn project_deletion_waits_for_a_concurrent_link() {
        let mut l = live().await;
        let id = l.create("main").await;
        drain(&mut l.rx_a);
        let mut tx = l.state.db.begin().await.unwrap();
        link::link(
            &mut tx,
            &l.state.secrets,
            id,
            l.production,
            None,
            false,
            l.owner,
            0.0,
        )
        .await
        .unwrap();
        let (state, session, project) = (l.state.clone(), l.session.clone(), l.project);
        let deletion = tokio::spawn(async move {
            send(
                &state,
                &session,
                "DELETE",
                &format!("/api/projects/{project}"),
                None,
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        tx.commit().await.unwrap();
        let r = deletion.await.unwrap();
        assert_eq!(r.status, 204, "{}", r.raw);
        let to_a = drain(&mut l.rx_a);
        let sent: Vec<Uuid> = ensures(&to_a)
            .iter()
            .inspect(|s| assert!(s.link.is_none()))
            .map(|s| s.database_id.0)
            .collect();
        assert_eq!(sent, vec![id]);
        assert_eq!(l.count("SELECT count(*) FROM database_links").await, 0);
    }

    /// M2 : le mot de passe application seul, et pas seulement l'URL
    /// entiere, est masque dans les journaux du projet lie.
    #[tokio::test]
    async fn app_password_alone_is_redacted_in_the_project_logs() {
        let l = live().await;
        let id = l.create("main").await;
        let mut tx = l.state.db.begin().await.unwrap();
        link::link(
            &mut tx,
            &l.state.secrets,
            id,
            l.production,
            None,
            false,
            l.owner,
            0.0,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let app = l.app_password(id).await;
        let redactor = l.state.logs.project_redactor(l.project).await.unwrap();
        let line = redactor.redact_line(&format!("connexion refusee pour {app} ici"));
        assert!(!line.contains(&app), "mot de passe seul non masque");

        // Base non liee : son mot de passe n'appartient a aucun projet.
        let other = l.create("other").await;
        let other_app = l.app_password(other).await;
        l.state.logs.invalidate(l.project);
        let redactor = l.state.logs.project_redactor(l.project).await.unwrap();
        let line = redactor.redact_line(&format!("x {other_app} y"));
        assert!(line.contains(&other_app), "base non liee masquee a tort");
    }
}
