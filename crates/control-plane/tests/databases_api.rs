//! API des bases de donnees (v0.2, tranche 3, tache 10) : liste, moteurs,
//! creation, stockage, redemarrage, mise a jour d'image et suppression, avec
//! les droits de D1 et la confirmation renforcee de la suppression.
//! PostgreSQL requis (voir `common::database`).

mod common;

use std::io::Write;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use api_types::databases::{
    DatabaseCredentials, DeleteDatabaseBody, ReplicaCredentials, RevealBody,
};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use control_plane::auth::password;
use control_plane::domain::databases::{Secrets, ops, store};
use control_plane::state::AppState;
use proto::{ControlToAgent, DatabaseOpKind};
use serde_json::{Value, json};
use shared::databases::{Engine, connection_url};
use shared::ids::ServerId;
use tokio::sync::mpsc::Receiver;
use uuid::Uuid;
use zeroize::Zeroizing;

use common::api::{Reply, Req, call};

/// Mot de passe des comptes du panneau, tire a l'execution (jamais de
/// litteral, CodeQL).
static PASSWORD: LazyLock<String> =
    LazyLock::new(|| ["essai-", &Uuid::new_v4().simple().to_string()].concat());

/// Serveur distant, agent en protocole `proto` (NULL : jamais connecte).
async fn server(state: &AppState, name: &str, proto: Option<i32>) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint, proto_version, last_seen_at) \
         VALUES ($1, $2, 'remote', 'node', $1::text, $3, CASE WHEN $3 IS NULL THEN NULL ELSE now() END)",
    )
    .bind(id)
    .bind(name)
    .bind(proto)
    .execute(&state.db)
    .await
    .unwrap();
    id
}

/// Compte `role` connecte : (identifiant, (cookie, jeton CSRF)).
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
) -> Reply {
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

fn drain(rx: &mut Receiver<ControlToAgent>) -> Vec<ControlToAgent> {
    let mut out = Vec::new();
    while let Ok(m) = rx.try_recv() {
        if !matches!(m, ControlToAgent::RequestState) {
            out.push(m);
        }
    }
    out
}

async fn count(state: &AppState, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(&state.db)
        .await
        .unwrap()
}

/// Serveur v8 connecte (A) et une session par role.
struct Api {
    state: AppState,
    _pg: common::TestDb,
    a: Uuid,
    rx_a: Receiver<ControlToAgent>,
    owner: (Uuid, (String, String)),
    admin: (Uuid, (String, String)),
    ops: (Uuid, (String, String)),
    developer: (Uuid, (String, String)),
    viewer: (Uuid, (String, String)),
}

async fn api() -> Api {
    let (state, pg) = common::state().await;
    let a = server(&state, "noeud-a", Some(8)).await;
    let rx_a = state.agents.attach_channel(ServerId(a));
    let owner = login(&state, "owner").await;
    let admin = login(&state, "admin").await;
    let ops = login(&state, "ops").await;
    let developer = login(&state, "developer").await;
    let viewer = login(&state, "viewer").await;
    Api {
        state,
        _pg: pg,
        a,
        rx_a,
        owner,
        admin,
        ops,
        developer,
        viewer,
    }
}

impl Api {
    /// Base `name` creee par le developpeur sur A (202 attendu).
    async fn create(&mut self, name: &str, engine: &str, version: &str) -> Uuid {
        let r = self
            .post_create(&self.developer.1.clone(), name, engine, version)
            .await;
        assert_eq!(r.status, 202, "{}", r.raw);
        drain(&mut self.rx_a);
        Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap()
    }

    async fn post_create(
        &self,
        session: &(String, String),
        name: &str,
        engine: &str,
        version: &str,
    ) -> Reply {
        send(
            &self.state,
            session,
            "POST",
            "/api/databases",
            Some(json!({
                "name": name,
                "engine": engine,
                "version": version,
                "server_id": self.a,
                "storage_gb": 10,
            })),
        )
        .await
    }

    async fn audits(&self, action: &str) -> Vec<(Option<Uuid>, Value)> {
        sqlx::query_as("SELECT actor_id, detail FROM audit_events WHERE action = $1 ORDER BY at")
            .bind(action)
            .fetch_all(&self.state.db)
            .await
            .unwrap()
    }

    /// Mots de passe en clair de la base (jamais affiches).
    async fn secrets(&self, id: Uuid) -> Secrets {
        let mut conn = self.state.db.acquire().await.unwrap();
        store::open_secrets(&mut conn, &self.state.secrets, id)
            .await
            .unwrap()
    }

    async fn reveal(&self, session: &(String, String), id: Uuid, body: Option<Value>) -> Reply {
        send(
            &self.state,
            session,
            "POST",
            &format!("/api/databases/{id}/credentials"),
            body,
        )
        .await
    }

    /// Projet image `name` cree par le proprietaire, production sur A :
    /// (projet, environnement production).
    async fn project(&mut self, name: &str) -> (Uuid, Uuid) {
        let a = self.a;
        self.project_on(name, a).await
    }

    async fn project_on(&mut self, name: &str, server: Uuid) -> (Uuid, Uuid) {
        sqlx::query(
            "UPDATE servers SET public_ipv4 = '198.51.100.9'::inet \
             WHERE id = $1 AND public_ipv4 IS NULL",
        )
        .bind(server)
        .execute(&self.state.db)
        .await
        .unwrap();
        let owner = self.owner.1.clone();
        let r = send(
            &self.state,
            &owner,
            "POST",
            "/api/projects",
            Some(json!({
                "name": name,
                "source": { "type": "image", "image": "ghcr.io/acme/app:1" },
                "internal_port": 8080,
                "server_id": server,
            })),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
        let project = Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap();
        let production: Uuid = sqlx::query_scalar(
            "SELECT id FROM environments WHERE project_id = $1 AND name = 'production'",
        )
        .bind(project)
        .fetch_one(&self.state.db)
        .await
        .unwrap();
        drain(&mut self.rx_a);
        (project, production)
    }

    /// `PUT /api/databases/{id}/link` vers l'environnement `production` du
    /// projet, champs de `extra` en plus (ou a la place).
    async fn link(
        &self,
        session: &(String, String),
        id: Uuid,
        project: Uuid,
        extra: Value,
    ) -> Reply {
        let mut body = json!({ "project_id": project, "environment": "production" });
        if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                b.insert(k.clone(), v.clone());
            }
        }
        send(
            &self.state,
            session,
            "PUT",
            &format!("/api/databases/{id}/link"),
            Some(body),
        )
        .await
    }

    async fn exists(&self, id: Uuid) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM databases WHERE id = $1)")
            .bind(id)
            .fetch_one(&self.state.db)
            .await
            .unwrap()
    }
}

/// Image epinglee d'une version precedente de Ciphera (digest fictif).
const OLD_IMAGE: &str = "docker.io/library/postgres:17.0@sha256:0000000000000000000000000000000000000000000000000000000000000000";

fn delete_body(name: &str, password: &str) -> Value {
    json!({ "confirm_name": name, "password": password })
}

#[tokio::test]
async fn developer_creates_a_database() {
    let mut t = api().await;
    let dev = t.developer.clone();
    let r = t.post_create(&dev.1, "main", "postgresql", "17").await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let view = r.json();
    let id = Uuid::parse_str(view["id"].as_str().unwrap()).unwrap();
    assert_eq!(view["name"], "main");
    assert_eq!(view["engine"], "postgresql");
    assert_eq!(view["version"], "17");
    assert_eq!(view["server"]["id"], t.a.to_string());
    assert_eq!(view["server"]["name"], "noeud-a");
    assert_eq!(view["server"]["online"], true);
    assert_eq!(view["storage_gb"], 10);
    assert_eq!(view["state"], "creating");
    assert_eq!(view["host"], "main.db.internal");
    assert_eq!(view["port"], 5432);
    assert_eq!(view["user"], "main");
    assert_eq!(view["max_connections"], 100);
    assert_eq!(view["link"], Value::Null);
    assert_eq!(view["replicas"], json!([]));
    assert_eq!(view["pending_op"], Value::Null);
    assert_eq!(view["update_available"], false);
    assert_eq!(view["auto_created"], false);
    assert_eq!(view["storage_warning"], false);

    // L'etat voulu part a l'agent du serveur de la base.
    let sent = drain(&mut t.rx_a);
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ControlToAgent::EnsureDatabase(spec) if spec.database_id.0 == id
        )),
        "EnsureDatabase attendu"
    );

    // Audit sans secret : moteur, version, serveur, stockage.
    let audits = t.audits("database.create").await;
    assert_eq!(audits.len(), 1);
    let (actor, detail) = &audits[0];
    assert_eq!(*actor, Some(dev.0));
    assert_eq!(detail["database_id"], id.to_string());
    assert_eq!(detail["name"], "main");
    assert_eq!(detail["engine"], "postgresql");
    assert_eq!(detail["version"], "17");
    assert_eq!(detail["server_id"], t.a.to_string());
    assert_eq!(detail["storage_gb"], 10);

    // Lecture par la liste et par l'identifiant.
    let r = send(&t.state, &dev.1, "GET", "/api/databases", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json().as_array().unwrap().len(), 1);
    let r = send(
        &t.state,
        &dev.1,
        "GET",
        &format!("/api/databases/{id}"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["name"], "main");
}

#[tokio::test]
async fn engines_list_the_catalog() {
    let t = api().await;
    let r = send(&t.state, &t.viewer.1, "GET", "/api/databases/engines", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let engines = r.json();
    let names: Vec<&str> = engines
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["engine"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["postgresql", "mysql", "mariadb", "mongodb", "redis"]
    );
    let pg = &engines[0];
    assert_eq!(pg["label"], "PostgreSQL");
    assert_eq!(pg["versions"], json!(["17", "16"]));
    assert_eq!(pg["replicas"], true);
    assert_eq!(pg["default_variable"], "DATABASE_URL");
    let redis = &engines[4];
    assert_eq!(redis["replicas"], false);
    assert_eq!(redis["default_variable"], "REDIS_URL");
}

#[tokio::test]
async fn viewer_lists_but_cannot_create() {
    let mut t = api().await;
    t.create("main", "postgresql", "17").await;
    let viewer = t.viewer.1.clone();
    let r = send(&t.state, &viewer, "GET", "/api/databases", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json().as_array().unwrap().len(), 1);
    let r = t.post_create(&viewer, "other", "redis", "8").await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    assert_eq!(count(&t.state, "SELECT count(*) FROM databases").await, 1);
    assert!(drain(&mut t.rx_a).is_empty(), "rien n'est envoye");
}

#[tokio::test]
async fn viewer_cannot_restart_or_resize() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let viewer = t.viewer.1.clone();
    let r = send(
        &t.state,
        &viewer,
        "POST",
        &format!("/api/databases/{id}/restart"),
        None,
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    let r = send(
        &t.state,
        &viewer,
        "PATCH",
        &format!("/api/databases/{id}"),
        Some(json!({ "storage_gb": 20 })),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM database_ops").await,
        0
    );
    assert_eq!(
        count(&t.state, "SELECT storage_gb::int8 FROM databases").await,
        10
    );
}

#[tokio::test]
async fn viewer_cannot_update_image() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    sqlx::query("UPDATE databases SET image = $2 WHERE id = $1")
        .bind(id)
        .bind(OLD_IMAGE)
        .execute(&t.state.db)
        .await
        .unwrap();
    let r = send(
        &t.state,
        &t.viewer.1,
        "POST",
        &format!("/api/databases/{id}/update"),
        None,
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    let image: String = sqlx::query_scalar("SELECT image FROM databases WHERE id = $1")
        .bind(id)
        .fetch_one(&t.state.db)
        .await
        .unwrap();
    assert_eq!(image, OLD_IMAGE);
}

#[tokio::test]
async fn ops_cannot_delete() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let r = send(
        &t.state,
        &t.ops.1,
        "DELETE",
        &format!("/api/databases/{id}"),
        Some(delete_body("main", &PASSWORD)),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    assert!(t.exists(id).await);
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM mfa_attempts").await,
        0
    );
}

#[tokio::test]
async fn developer_cannot_delete() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let r = send(
        &t.state,
        &t.developer.1,
        "DELETE",
        &format!("/api/databases/{id}"),
        Some(delete_body("main", &PASSWORD)),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    assert!(t.exists(id).await);
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM mfa_attempts").await,
        0
    );
}

#[tokio::test]
async fn admin_deletes_with_step_up_and_exact_name() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let admin = t.admin.clone();
    let path = format!("/api/databases/{id}");

    // Sans mot de passe : refus, rien n'est efface.
    let r = send(
        &t.state,
        &admin.1,
        "DELETE",
        &path,
        Some(json!({ "confirm_name": "main" })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert!(t.exists(id).await);

    // Mauvais mot de passe : 401, audit d'echec, la base reste.
    let wrong = [PASSWORD.as_str(), "-faux"].concat();
    let r = send(
        &t.state,
        &admin.1,
        "DELETE",
        &path,
        Some(delete_body("main", &wrong)),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "invalid_credentials");
    assert!(t.exists(id).await);
    let failures = t.audits("database.delete.failure").await;
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].1["database_id"], json!(id));
    assert_eq!(failures[0].1["name"], "main");
    assert!(drain(&mut t.rx_a).is_empty());

    // Nom exact et bon mot de passe : supprimee, retrait envoye.
    let r = send(
        &t.state,
        &admin.1,
        "DELETE",
        &path,
        Some(delete_body("main", &PASSWORD)),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert!(!t.exists(id).await);
    let sent = drain(&mut t.rx_a);
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ControlToAgent::RemoveDatabase { database_id } if database_id.0 == id
        )),
        "RemoveDatabase attendu"
    );
    let audits = t.audits("database.delete").await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].0, Some(admin.0));

    // Deja supprimee : 404, sans essai.
    let before = count(&t.state, "SELECT count(*) FROM mfa_attempts").await;
    let r = send(
        &t.state,
        &admin.1,
        "DELETE",
        &path,
        Some(delete_body("main", &PASSWORD)),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
    assert_eq!(r.code(), "database_not_found");
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM mfa_attempts").await,
        before
    );
}

#[tokio::test]
async fn wrong_name_is_refused_before_step_up() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let wrong = [PASSWORD.as_str(), "-faux"].concat();
    for name in ["other", "MAIN", "main ", ""] {
        for password in [PASSWORD.as_str(), wrong.as_str()] {
            let r = send(
                &t.state,
                &t.owner.1,
                "DELETE",
                &format!("/api/databases/{id}"),
                Some(delete_body(name, password)),
            )
            .await;
            assert_eq!(r.status, 422, "{name:?} : {}", r.raw);
            assert_eq!(r.code(), "confirm_name_mismatch");
        }
    }
    assert!(t.exists(id).await);
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM mfa_attempts").await,
        0
    );
    assert!(t.audits("database.delete.failure").await.is_empty());
}

#[tokio::test]
async fn views_never_contain_a_password() {
    let t = &mut api().await;
    let dev = t.developer.1.clone();
    let r = t.post_create(&dev, "main", "postgresql", "17").await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let id = Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap();
    let mut replies = vec![r.raw];
    for (method, path, body) in [
        ("GET", "/api/databases".to_owned(), None),
        ("GET", format!("/api/databases/{id}"), None),
        (
            "PATCH",
            format!("/api/databases/{id}"),
            Some(json!({ "storage_gb": 20 })),
        ),
        ("POST", format!("/api/databases/{id}/restart"), None),
        // Refusee (operation en attente) : l'erreur non plus.
        ("POST", format!("/api/databases/{id}/update"), None),
    ] {
        let r = send(&t.state, &dev, method, &path, body).await;
        assert!(r.status < 500, "{method} {path} : {}", r.raw);
        replies.push(r.raw);
    }
    // Suppression refusee (mauvais mot de passe) : ni la reponse 401 ni
    // l'audit `database.delete.failure` (revue Q10, M4).
    let wrong = [PASSWORD.as_str(), "-faux"].concat();
    let r = send(
        &t.state,
        &t.admin.1,
        "DELETE",
        &format!("/api/databases/{id}"),
        Some(delete_body("main", &wrong)),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    replies.push(r.raw);
    assert_eq!(t.audits("database.delete.failure").await.len(), 1);
    let audit: Vec<String> = sqlx::query_scalar("SELECT detail::text FROM audit_events")
        .fetch_all(&t.state.db)
        .await
        .unwrap();
    replies.extend(audit);

    let mut conn = t.state.db.acquire().await.unwrap();
    let secrets = store::open_secrets(&mut conn, &t.state.secrets, id)
        .await
        .unwrap();
    let mut passwords = vec![secrets.app.clone(), secrets.admin.clone()];
    passwords.extend(secrets.replication.clone());
    for text in &replies {
        for p in &passwords {
            // Jamais la valeur dans le message d'echec.
            assert!(!text.contains(p.as_str()), "mot de passe dans une reponse");
        }
    }
}

#[tokio::test]
async fn server_shows_its_database_count() {
    let t = &mut api().await;
    let path = format!("/api/servers/{}", t.a);
    let r = send(&t.state, &t.viewer.1, "GET", &path, None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["databases"], 0);
    t.create("main", "postgresql", "17").await;
    t.create("cache", "redis", "8").await;
    let r = send(&t.state, &t.viewer.1, "GET", &path, None).await;
    assert_eq!(r.json()["databases"], 2);
    let r = send(&t.state, &t.viewer.1, "GET", "/api/servers", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let listed = r.raw;
    assert!(listed.contains("\"databases\":2"), "{listed}");
}

#[test]
fn delete_body_debug_is_masked() {
    let password = ["essai-", &Uuid::new_v4().simple().to_string()].concat();
    let code = ["12", "34", "56"].concat();
    let body = DeleteDatabaseBody {
        confirm_name: "main".into(),
        password: Zeroizing::new(password.clone()),
        code: Some(Zeroizing::new(code.clone())),
    };
    let shown = format!("{body:?}");
    assert!(shown.contains("main"));
    assert!(!shown.contains(&password), "mot de passe visible");
    assert!(!shown.contains(&code), "code visible");
}

#[tokio::test]
async fn create_refusals_have_fixed_codes() {
    let mut t = api().await;
    let dev = t.developer.1.clone();
    let draining = server(&t.state, "noeud-drain", Some(8)).await;
    sqlx::query("UPDATE servers SET draining_at = now() WHERE id = $1")
        .bind(draining)
        .execute(&t.state.db)
        .await
        .unwrap();
    let revoked = server(&t.state, "noeud-revoque", Some(8)).await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(revoked)
        .execute(&t.state.db)
        .await
        .unwrap();
    let old = server(&t.state, "noeud-v7", Some(7)).await;
    let never = server(&t.state, "noeud-neuf", None).await;
    t.create("main", "postgresql", "17").await;

    let body = |name: &str, engine: &str, version: &str, server: String, storage: u32| {
        json!({
            "name": name, "engine": engine, "version": version,
            "server_id": server, "storage_gb": storage,
        })
    };
    let a = t.a.to_string();
    let cases = [
        (
            body("public", "postgresql", "17", a.clone(), 10),
            422,
            "invalid_name",
        ),
        (
            body("main-r1", "postgresql", "17", a.clone(), 10),
            422,
            "invalid_name",
        ),
        (
            body("none", "redis", "8", a.clone(), 10),
            422,
            "invalid_name",
        ),
        (
            body("ciphera-x", "redis", "8", a.clone(), 10),
            422,
            "invalid_name",
        ),
        (
            body("Main", "redis", "8", a.clone(), 10),
            422,
            "invalid_name",
        ),
        (
            body("cache", "oracle", "8", a.clone(), 10),
            422,
            "unknown_engine",
        ),
        (
            body("cache", "redis", "7", a.clone(), 10),
            422,
            "unknown_version",
        ),
        (
            body("cache", "redis", "8", a.clone(), 15),
            422,
            "invalid_storage",
        ),
        (
            body("cache", "redis", "8", "pas-un-uuid".into(), 10),
            422,
            "unknown_server",
        ),
        (
            body("cache", "redis", "8", Uuid::new_v4().to_string(), 10),
            422,
            "unknown_server",
        ),
        (
            body("cache", "redis", "8", draining.to_string(), 10),
            409,
            "server_draining",
        ),
        (
            body("cache", "redis", "8", revoked.to_string(), 10),
            409,
            "server_revoked",
        ),
        (
            body("cache", "redis", "8", old.to_string(), 10),
            409,
            "agent_outdated",
        ),
        (
            body("cache", "redis", "8", never.to_string(), 10),
            409,
            "agent_outdated",
        ),
        (body("main", "redis", "8", a.clone(), 10), 409, "name_taken"),
    ];
    for (body, status, code) in cases {
        let r = send(&t.state, &dev, "POST", "/api/databases", Some(body.clone())).await;
        assert_eq!(r.status, status, "{body} : {}", r.raw);
        assert_eq!(r.code(), code, "{body} : {}", r.raw);
    }
    let r = send(
        &t.state,
        &dev,
        "POST",
        "/api/databases",
        Some(json!({ "name": "x" })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "validation_failed");
    assert_eq!(count(&t.state, "SELECT count(*) FROM databases").await, 1);
    assert_eq!(t.audits("database.create").await.len(), 1);
    assert!(drain(&mut t.rx_a).is_empty());
}

#[tokio::test]
async fn resize_grows_refuses_shrink_and_pending_op() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let dev = t.developer.clone();
    let path = format!("/api/databases/{id}");
    let r = send(
        &t.state,
        &dev.1,
        "PATCH",
        &path,
        Some(json!({ "storage_gb": 20 })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["storage_gb"], 20);
    let audits = t.audits("database.update").await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].0, Some(dev.0));
    assert_eq!(audits[0].1["previous_storage_gb"], 10);
    assert_eq!(audits[0].1["storage_gb"], 20);

    let r = send(
        &t.state,
        &dev.1,
        "PATCH",
        &path,
        Some(json!({ "storage_gb": 10 })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "storage_shrink");
    let r = send(
        &t.state,
        &dev.1,
        "PATCH",
        &path,
        Some(json!({ "storage_gb": 30 })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "invalid_storage");

    // Operation en attente : changement refuse (D15).
    let r = send(&t.state, &dev.1, "POST", &format!("{path}/restart"), None).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let r = send(
        &t.state,
        &dev.1,
        "PATCH",
        &path,
        Some(json!({ "storage_gb": 50 })),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "op_pending");
    assert_eq!(t.audits("database.update").await.len(), 1);
}

#[tokio::test]
async fn restart_and_update_image_are_sent_and_audited() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let ops = t.ops.clone();
    let path = format!("/api/databases/{id}");

    // Mise a jour d'image disponible : signalee, puis appliquee par ops.
    sqlx::query("UPDATE databases SET image = $2 WHERE id = $1")
        .bind(id)
        .bind(OLD_IMAGE)
        .execute(&t.state.db)
        .await
        .unwrap();
    let r = send(&t.state, &ops.1, "GET", &path, None).await;
    assert_eq!(r.json()["update_available"], true);
    let r = send(&t.state, &ops.1, "POST", &format!("{path}/update"), None).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(r.json()["update_available"], false);
    let sent = drain(&mut t.rx_a);
    assert!(
        sent.iter()
            .any(|m| matches!(m, ControlToAgent::EnsureDatabase(s) if s.database_id.0 == id)),
        "etat voulu renvoye"
    );
    let audits = t.audits("database.update_image").await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].0, Some(ops.0));
    assert_eq!(audits[0].1["previous_image"], OLD_IMAGE);

    // Redemarrage : operation envoyee, en attente, auditee.
    let r = send(&t.state, &ops.1, "POST", &format!("{path}/restart"), None).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(r.json()["pending_op"], "restart");
    let sent = drain(&mut t.rx_a);
    assert!(
        sent.iter().any(
            |m| matches!(m, ControlToAgent::DatabaseOp { database_id, .. } if database_id.0 == id)
        ),
        "operation envoyee"
    );
    let audits = t.audits("database.restart").await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].0, Some(ops.0));

    // Une seule operation a la fois, et pas de changement d'image pendant.
    let r = send(&t.state, &ops.1, "POST", &format!("{path}/restart"), None).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "op_pending");
    let r = send(&t.state, &ops.1, "POST", &format!("{path}/update"), None).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "op_pending");
    assert_eq!(t.audits("database.restart").await.len(), 1);
    assert_eq!(t.audits("database.update_image").await.len(), 1);
}

#[tokio::test]
async fn unknown_database_is_404() {
    let t = &mut api().await;
    let owner = t.owner.1.clone();
    for id in [Uuid::new_v4().to_string(), "pas-un-uuid".to_owned()] {
        let path = format!("/api/databases/{id}");
        for (method, path, body) in [
            ("GET", path.clone(), None),
            ("PATCH", path.clone(), Some(json!({ "storage_gb": 20 }))),
            ("POST", format!("{path}/restart"), None),
            ("POST", format!("{path}/update"), None),
            ("DELETE", path.clone(), Some(delete_body("main", &PASSWORD))),
            (
                "POST",
                format!("{path}/credentials"),
                Some(json!({ "password": PASSWORD.as_str() })),
            ),
            ("POST", format!("{path}/rotate"), None),
            (
                "PUT",
                format!("{path}/replicas"),
                Some(json!({ "count": 1 })),
            ),
        ] {
            let r = send(&t.state, &owner, method, &path, body).await;
            assert_eq!(r.status, 404, "{method} {path} : {}", r.raw);
            assert_eq!(r.code(), "database_not_found", "{method} {path}");
        }
    }
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM mfa_attempts").await,
        0
    );
}

#[tokio::test]
async fn view_reports_storage_and_connections() {
    let t = &mut api().await;
    let pg = t.create("main", "postgresql", "17").await;
    let mongo = t.create("docs", "mongodb", "8.0").await;
    sqlx::query(
        "UPDATE databases SET used_bytes = 8500000000, connections = 7, state = 'running' \
         WHERE id = $1",
    )
    .bind(pg)
    .execute(&t.state.db)
    .await
    .unwrap();
    let r = send(
        &t.state,
        &t.viewer.1,
        "GET",
        &format!("/api/databases/{pg}"),
        None,
    )
    .await;
    let v = r.json();
    assert_eq!(v["state"], "running");
    assert_eq!(v["used_bytes"], 8_500_000_000u64);
    assert_eq!(v["storage_warning"], true);
    assert_eq!(v["connections"], 7);
    assert_eq!(v["max_connections"], 100);
    let r = send(
        &t.state,
        &t.viewer.1,
        "GET",
        &format!("/api/databases/{mongo}"),
        None,
    )
    .await;
    let v = r.json();
    assert_eq!(v["max_connections"], Value::Null);
    assert_eq!(v["used_bytes"], Value::Null);
    assert_eq!(v["storage_warning"], false);
    assert_eq!(v["port"], 27017);
}

// --- Tache 11 : identifiants, rotation, replicas ----------------------------

fn reveal_body(password: &str) -> Option<Value> {
    Some(json!({ "password": password }))
}

/// Un champ inconnu est refuse par chaque corps (revue Q10, M4 ; la tache 12
/// s'appuie sur ce refus pour `link`).
#[tokio::test]
async fn unknown_fields_are_refused() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let dev = t.developer.1.clone();
    let path = format!("/api/databases/{id}");
    let cases = [
        (
            "POST",
            "/api/databases".to_owned(),
            json!({
                "name": "other", "engine": "redis", "version": "8",
                "server_id": t.a, "storage_gb": 10, "owner": "x",
            }),
        ),
        (
            "PATCH",
            path.clone(),
            json!({ "storage_gb": 20, "name": "x" }),
        ),
        (
            "PUT",
            format!("{path}/replicas"),
            json!({ "count": 1, "sync": true }),
        ),
        (
            "POST",
            format!("{path}/credentials"),
            json!({ "password": PASSWORD.as_str(), "account": "admin" }),
        ),
        // Tache 12 : corps du lien, seul ou dans la creation.
        (
            "PUT",
            format!("{path}/link"),
            json!({ "project_id": Uuid::new_v4(), "environment": "production", "value": "x" }),
        ),
        (
            "POST",
            "/api/databases".to_owned(),
            json!({
                "name": "other", "engine": "redis", "version": "8",
                "server_id": t.a, "storage_gb": 10,
                "link": { "project_id": Uuid::new_v4(), "environment": "production", "secret": false },
            }),
        ),
    ];
    for (method, path, body) in cases {
        let r = send(&t.state, &dev, method, &path, Some(body)).await;
        assert_eq!(r.status, 422, "{method} {path} : {}", r.raw);
        assert_eq!(r.code(), "validation_failed", "{method} {path}");
    }
    let r = send(
        &t.state,
        &t.owner.1,
        "DELETE",
        &path,
        Some(json!({ "confirm_name": "main", "password": PASSWORD.as_str(), "force": true })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "validation_failed");
    assert!(t.exists(id).await);
    assert_eq!(count(&t.state, "SELECT count(*) FROM databases").await, 1);
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM database_replicas").await,
        0
    );
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM mfa_attempts").await,
        0
    );
    assert!(t.audits("database.credentials.reveal").await.is_empty());
}

#[tokio::test]
async fn reveal_requires_step_up() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let dev = t.developer.clone();

    // Sans mot de passe : 422, aucun essai.
    for body in [None, Some(json!({})), Some(json!({ "code": "123456" }))] {
        let r = t.reveal(&dev.1, id, body).await;
        assert_eq!(r.status, 422, "{}", r.raw);
        assert!(
            ["password_required", "validation_failed"].contains(&r.code().as_str().unwrap()),
            "{}",
            r.raw
        );
    }
    let r = t.reveal(&dev.1, id, Some(json!({}))).await;
    assert_eq!(r.code(), "password_required");
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM mfa_attempts").await,
        0
    );

    // Mauvais mot de passe : 401, echec audite, rien n'est revele.
    let wrong = [PASSWORD.as_str(), "-faux"].concat();
    let r = t.reveal(&dev.1, id, reveal_body(&wrong)).await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(r.code(), "invalid_credentials");
    let failures = t.audits("database.credentials.failure").await;
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, Some(dev.0));
    // La base visee est nommee (revue Q11, M2), sans aucune valeur secrete.
    assert_eq!(failures[0].1["database_id"], json!(id));
    assert_eq!(failures[0].1["name"], "main");
    assert_eq!(failures[0].1["reason"], "invalid_credentials");
    assert!(!failures[0].1.to_string().contains(wrong.as_str()));
    assert!(t.audits("database.credentials.reveal").await.is_empty());
    let app = t.secrets(id).await.app;
    assert!(!r.raw.contains(app.as_str()), "mot de passe dans un refus");

    // Bon mot de passe : 200.
    let r = t.reveal(&dev.1, id, reveal_body(&PASSWORD)).await;
    assert_eq!(r.status, 200, "{}", r.code());
    assert_eq!(t.audits("database.credentials.reveal").await.len(), 1);

    // Base introuvable : 404 avant la confirmation, aucun essai de plus.
    let before = count(&t.state, "SELECT count(*) FROM mfa_attempts").await;
    let r = t.reveal(&dev.1, Uuid::new_v4(), reveal_body(&wrong)).await;
    assert_eq!(r.status, 404, "{}", r.raw);
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM mfa_attempts").await,
        before
    );
    assert_eq!(t.audits("database.credentials.failure").await.len(), 1);
}

#[tokio::test]
async fn viewer_cannot_reveal() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let r = t.reveal(&t.viewer.1, id, reveal_body(&PASSWORD)).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM mfa_attempts").await,
        0
    );
    assert!(t.audits("database.credentials.reveal").await.is_empty());
    assert!(t.audits("database.credentials.failure").await.is_empty());
}

/// D1 : ops et developpeur (`Databases` ecriture) revelent aussi.
#[tokio::test]
async fn writers_reveal_with_step_up() {
    let t = &mut api().await;
    let id = t.create("main", "redis", "8").await;
    for session in [&t.owner, &t.admin, &t.ops, &t.developer] {
        let r = t.reveal(&session.1, id, reveal_body(&PASSWORD)).await;
        assert_eq!(r.status, 200, "{}", r.code());
    }
    assert_eq!(t.audits("database.credentials.reveal").await.len(), 4);
}

#[tokio::test]
async fn reveal_is_audited_without_values() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let dev = t.developer.clone();
    let r = t.reveal(&dev.1, id, reveal_body(&PASSWORD)).await;
    assert_eq!(r.status, 200, "{}", r.code());
    let audits = t.audits("database.credentials.reveal").await;
    assert_eq!(audits.len(), 1);
    let (actor, detail) = &audits[0];
    assert_eq!(*actor, Some(dev.0));
    assert_eq!(detail["database_id"], id.to_string());
    assert_eq!(detail["name"], "main");
    assert_eq!(detail["account"], "app");
    let s = t.secrets(id).await;
    let all: Vec<String> = sqlx::query_scalar("SELECT detail::text FROM audit_events")
        .fetch_all(&t.state.db)
        .await
        .unwrap();
    let mut passwords = vec![s.app.clone(), s.admin.clone()];
    passwords.extend(s.replication.clone());
    for text in &all {
        for p in &passwords {
            assert!(!text.contains(p.as_str()), "mot de passe dans l'audit");
        }
    }
}

#[tokio::test]
async fn reveal_response_is_not_cacheable() {
    let t = &mut api().await;
    let id = t.create("main", "mysql", "8.4").await;
    let r = t.reveal(&t.developer.1, id, reveal_body(&PASSWORD)).await;
    assert_eq!(r.status, 200, "{}", r.code());
    assert_eq!(r.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        r.headers.get("pragma").and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
}

#[tokio::test]
async fn reveal_never_returns_the_admin_password() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let dev = t.developer.1.clone();
    let r = send(
        &t.state,
        &dev,
        "PUT",
        &format!("/api/databases/{id}/replicas"),
        Some(json!({ "count": 2 })),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.raw);

    let r = t.reveal(&dev, id, reveal_body(&PASSWORD)).await;
    assert_eq!(r.status, 200, "{}", r.code());
    let s = t.secrets(id).await;
    let admin = s.admin.as_str();
    let replication = s.replication.as_deref().expect("compte de replication");
    assert!(!r.raw.contains(admin), "mot de passe administration revele");
    assert!(
        !r.raw.contains(replication),
        "mot de passe replication revele"
    );

    // Compte application, compare a une valeur assemblee a l'execution.
    let c = r.json();
    assert_eq!(c["user"], "main");
    assert_eq!(c["host"], "main.db.internal");
    assert_eq!(c["port"], 5432);
    assert_eq!(c["database"], "main");
    assert!(
        c["password"].as_str() == Some(s.app.as_str()),
        "mot de passe revele different de celui de la base"
    );
    let url = connection_url(Engine::Postgresql, "main", &s.app, "main.db.internal");
    assert!(
        c["url"].as_str() == Some(url.as_str()),
        "URL revelee differente de celle de la base"
    );
    let replicas = c["replicas"].as_array().unwrap();
    assert_eq!(replicas.len(), 2);
    for (i, replica) in replicas.iter().enumerate() {
        let host = format!("main-r{}.db.internal", i + 1);
        assert_eq!(replica["index"], i + 1);
        assert_eq!(replica["host"], host.as_str());
        let url = connection_url(Engine::Postgresql, "main", &s.app, &host);
        assert!(
            replica["url"].as_str() == Some(url.as_str()),
            "URL de replica differente"
        );
    }

    // Redis : numero de base 0, aucun replica.
    let cache = t.create("cache", "redis", "8").await;
    let r = t.reveal(&dev, cache, reveal_body(&PASSWORD)).await;
    assert_eq!(r.status, 200, "{}", r.code());
    let c = r.json();
    assert_eq!(c["database"], "0");
    assert_eq!(c["port"], 6379);
    assert_eq!(c["replicas"], json!([]));
    let s = t.secrets(cache).await;
    assert!(
        !r.raw.contains(s.admin.as_str()),
        "mot de passe administration revele"
    );
}

#[test]
fn reveal_body_debug_is_masked() {
    let password = ["essai-", &Uuid::new_v4().simple().to_string()].concat();
    let code = ["65", "43", "21"].concat();
    let body = RevealBody {
        password: Some(Zeroizing::new(password.clone())),
        code: Some(Zeroizing::new(code.clone())),
    };
    let shown = format!("{body:?}");
    assert!(!shown.contains(&password), "mot de passe visible");
    assert!(!shown.contains(&code), "code visible");

    let creds = DatabaseCredentials {
        user: "main".into(),
        password: Zeroizing::new(password.clone()),
        host: "main.db.internal".into(),
        port: 5432,
        database: "main".into(),
        url: Zeroizing::new(["postgresql://main:", &password, "@main.db.internal"].concat()),
        replicas: vec![ReplicaCredentials {
            index: 1,
            host: "main-r1.db.internal".into(),
            url: Zeroizing::new(["postgresql://main:", &password, "@main-r1"].concat()),
        }],
    };
    let shown = format!("{creds:?}");
    assert!(shown.contains("main.db.internal"));
    assert!(!shown.contains(&password), "mot de passe visible");
}

/// Operation `RotatePassword` envoyee a l'agent : (op_id, mot de passe).
fn sent_rotation(sent: &[ControlToAgent], id: Uuid) -> Option<(Uuid, Zeroizing<String>)> {
    sent.iter().find_map(|m| match m {
        ControlToAgent::DatabaseOp {
            op_id,
            database_id,
            op: DatabaseOpKind::RotatePassword { password },
        } if database_id.0 == id => Some((*op_id, Zeroizing::new(password.expose().to_owned()))),
        _ => None,
    })
}

#[tokio::test]
async fn rotate_returns_an_op_and_audits() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let ops_user = t.ops.clone();
    let path = format!("/api/databases/{id}/rotate");
    let r = send(&t.state, &ops_user.1, "POST", &path, None).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let op = Uuid::parse_str(r.json()["op_id"].as_str().unwrap()).unwrap();
    let sent = drain(&mut t.rx_a);
    let (sent_op, _) = sent_rotation(&sent, id).expect("rotation envoyee");
    assert_eq!(sent_op, op);

    let audits = t.audits("database.rotate").await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].0, Some(ops_user.0));
    assert_eq!(audits[0].1["op_id"], op.to_string());
    assert_eq!(audits[0].1["account"], "app");

    // Une seule a la fois (D15), sans second audit.
    let r = send(&t.state, &ops_user.1, "POST", &path, None).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "op_pending");
    assert_eq!(t.audits("database.rotate").await.len(), 1);
    let r = send(
        &t.state,
        &ops_user.1,
        "GET",
        &format!("/api/databases/{id}"),
        None,
    )
    .await;
    assert_eq!(r.json()["pending_op"], "rotate");
}

#[tokio::test]
async fn viewer_cannot_rotate() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let r = send(
        &t.state,
        &t.viewer.1,
        "POST",
        &format!("/api/databases/{id}/rotate"),
        None,
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM database_ops").await,
        0
    );
    assert!(drain(&mut t.rx_a).is_empty());
    assert!(t.audits("database.rotate").await.is_empty());
}

#[tokio::test]
async fn replicas_only_for_postgresql() {
    let t = &mut api().await;
    let pg = t.create("main", "postgresql", "17").await;
    let cache = t.create("cache", "redis", "8").await;
    let dev = t.developer.clone();
    let put = |id: Uuid, count: Value| {
        let session = dev.1.clone();
        let state = t.state.clone();
        async move {
            send(
                &state,
                &session,
                "PUT",
                &format!("/api/databases/{id}/replicas"),
                Some(json!({ "count": count })),
            )
            .await
        }
    };

    let r = put(cache, json!(1)).await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "replicas_unsupported");
    let r = put(pg, json!(4)).await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "too_many_replicas");
    for bad in [json!(-1), json!(256), json!("2")] {
        let r = put(pg, bad).await;
        assert_eq!(r.status, 422, "{}", r.raw);
        assert_eq!(r.code(), "validation_failed");
    }
    assert!(t.audits("database.replicas").await.is_empty());

    let r = put(pg, json!(2)).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let view = r.json();
    assert_eq!(view["replicas"].as_array().unwrap().len(), 2);
    assert_eq!(view["replicas"][1]["host"], "main-r2.db.internal");
    let sent = drain(&mut t.rx_a);
    assert!(
        sent.iter().any(|m| matches!(
            m,
            ControlToAgent::EnsureDatabase(s) if s.database_id.0 == pg && s.replicas == [1, 2]
        )),
        "etat voulu avec deux replicas"
    );
    let audits = t.audits("database.replicas").await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].0, Some(dev.0));
    assert_eq!(audits[0].1["previous_count"], 0);
    assert_eq!(audits[0].1["count"], 2);

    // Meme nombre : rien ne change, aucun audit.
    let r = put(pg, json!(2)).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(t.audits("database.replicas").await.len(), 1);

    // Operation en attente : refus (D15).
    let r = send(
        &t.state,
        &dev.1,
        "POST",
        &format!("/api/databases/{pg}/rotate"),
        None,
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let r = put(pg, json!(0)).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "op_pending");
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM database_replicas").await,
        2
    );
    assert_eq!(t.audits("database.replicas").await.len(), 1);
}

#[tokio::test]
async fn viewer_cannot_change_replicas() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let r = send(
        &t.state,
        &t.viewer.1,
        "PUT",
        &format!("/api/databases/{id}/replicas"),
        Some(json!({ "count": 1 })),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    assert_eq!(
        count(&t.state, "SELECT count(*) FROM database_replicas").await,
        0
    );
    assert!(drain(&mut t.rx_a).is_empty());
}

/// Revue Q10, I1 : l'audit est ecrit dans la transaction du geste ; deux
/// appels simultanes n'en ecrivent qu'un.
#[tokio::test]
async fn concurrent_gestures_write_one_audit() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let (dev, ops_user) = (t.developer.1.clone(), t.ops.1.clone());
    let path = format!("/api/databases/{id}");

    sqlx::query("UPDATE databases SET image = $2 WHERE id = $1")
        .bind(id)
        .bind(OLD_IMAGE)
        .execute(&t.state.db)
        .await
        .unwrap();
    let update = format!("{path}/update");
    let (a, b) = tokio::join!(
        send(&t.state, &dev, "POST", &update, None),
        send(&t.state, &ops_user, "POST", &update, None),
    );
    assert_eq!((a.status, b.status), (202, 202), "{} / {}", a.raw, b.raw);
    assert_eq!(t.audits("database.update_image").await.len(), 1);

    let replicas = format!("{path}/replicas");
    let body = || Some(json!({ "count": 1 }));
    let (a, b) = tokio::join!(
        send(&t.state, &dev, "PUT", &replicas, body()),
        send(&t.state, &ops_user, "PUT", &replicas, body()),
    );
    assert_eq!((a.status, b.status), (202, 202), "{} / {}", a.raw, b.raw);
    assert_eq!(t.audits("database.replicas").await.len(), 1);

    let rotate = format!("{path}/rotate");
    let (a, b) = tokio::join!(
        send(&t.state, &dev, "POST", &rotate, None),
        send(&t.state, &ops_user, "POST", &rotate, None),
    );
    let mut statuses = [a.status, b.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [202, 409], "{} / {}", a.raw, b.raw);
    assert_eq!(t.audits("database.rotate").await.len(), 1);
    assert_eq!(
        count(
            &t.state,
            "SELECT count(*) FROM database_ops WHERE finished_at IS NULL"
        )
        .await,
        1
    );

    // Redemarrage : l'audit de la rotation close ne compte pas.
    let op: Uuid = sqlx::query_scalar("SELECT id FROM database_ops WHERE finished_at IS NULL")
        .fetch_one(&t.state.db)
        .await
        .unwrap();
    ops::on_op_result(&t.state, t.a, op, id, false, None)
        .await
        .unwrap();
    let restart = format!("{path}/restart");
    let (a, b) = tokio::join!(
        send(&t.state, &dev, "POST", &restart, None),
        send(&t.state, &ops_user, "POST", &restart, None),
    );
    let mut statuses = [a.status, b.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [202, 409], "{} / {}", a.raw, b.raw);
    assert_eq!(t.audits("database.restart").await.len(), 1);
}

/// Sortie de tous les journaux `tracing` du binaire de test (comme
/// `tests/servers.rs`).
fn captured_logs() -> Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Sink(sink.clone()))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("abonne tracing");
        buf
    })
    .clone()
}

struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Formes d'un mot de passe a chercher dans les journaux : en clair, en
/// base64 (standard et URL), en hexadecimal.
fn encodings(p: &str) -> Vec<String> {
    let hex: String = p.bytes().map(|b| format!("{b:02x}")).collect();
    vec![
        p.to_owned(),
        STANDARD.encode(p),
        URL_SAFE_NO_PAD.encode(p),
        hex.to_ascii_uppercase(),
        hex,
    ]
}

/// Point de revue 4, cote plan de controle : creation, revelation, rotation
/// refusee puis adoptee par le faux agent, sans aucun mot de passe dans les
/// journaux (niveau `trace`).
#[tokio::test]
async fn no_password_in_logs() {
    let logs = captured_logs();
    let t = &mut api().await;
    let dev = t.developer.1.clone();
    let id = t.create("main", "postgresql", "17").await;
    let initial = t.secrets(id).await;
    // Tache 12 : base reliee, sa variable geree est ecrite puis reecrite a
    // la rotation adoptee.
    let (project, _) = t.project("web").await;
    let r = t.link(&dev, id, project, json!({})).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    drain(&mut t.rx_a);

    let r = t.reveal(&dev, id, reveal_body(&PASSWORD)).await;
    assert_eq!(r.status, 200, "{}", r.code());
    let wrong = [PASSWORD.as_str(), "-faux"].concat();
    let r = t.reveal(&dev, id, reveal_body(&wrong)).await;
    assert_eq!(r.status, 401, "{}", r.raw);

    // Rotation refusee par l'agent : l'ancien mot de passe reste.
    let path = format!("/api/databases/{id}/rotate");
    let r = send(&t.state, &dev, "POST", &path, None).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let (op, refused) = sent_rotation(&drain(&mut t.rx_a), id).expect("rotation envoyee");
    ops::on_op_result(
        &t.state,
        t.a,
        op,
        id,
        false,
        Some("rotation refusee".into()),
    )
    .await
    .unwrap();
    assert!(
        t.secrets(id).await.app == initial.app,
        "mot de passe change malgre le refus"
    );

    // Rotation adoptee, puis revelee.
    let r = send(&t.state, &dev, "POST", &path, None).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let (op, adopted) = sent_rotation(&drain(&mut t.rx_a), id).expect("rotation envoyee");
    ops::on_op_result(&t.state, t.a, op, id, true, None)
        .await
        .unwrap();
    assert!(
        t.secrets(id).await.app == adopted,
        "mot de passe adopte different"
    );
    let r = t.reveal(&dev, id, reveal_body(&PASSWORD)).await;
    assert_eq!(r.status, 200, "{}", r.code());

    let text = String::from_utf8_lossy(&logs.lock().unwrap()).into_owned();
    assert!(!text.is_empty(), "aucun journal capture");
    let mut passwords = vec![
        initial.app.clone(),
        initial.admin.clone(),
        refused,
        adopted.clone(),
    ];
    passwords.extend(initial.replication.clone());
    for p in &passwords {
        for form in encodings(p) {
            assert!(!text.contains(&form), "mot de passe dans les journaux");
        }
    }
    for p in [&initial.app, &adopted] {
        let url = connection_url(Engine::Postgresql, "main", p, "main.db.internal");
        assert!(!text.contains(url.as_str()), "URL dans les journaux");
    }
}

// --- Tache 12 : lien a un environnement et variable geree -----------------

mod linking {
    use control_plane::domain::databases::link;
    use control_plane::domain::deployments::orchestrator::on_agent_message;
    use control_plane::domain::variables::{self as vars, Owner};
    use proto::AgentToControl;
    use shared::ids::DatabaseId;

    use super::*;

    /// Ligne `key` de l'environnement : (secret, base qui la gere, chiffre,
    /// valeur publique).
    type VarRow = (bool, Option<Uuid>, Option<Vec<u8>>, Option<String>);

    async fn variable(state: &AppState, environment: Uuid, key: &str) -> Option<VarRow> {
        sqlx::query_as(
            "SELECT secret, database_id, value_sealed, value FROM project_variables \
             WHERE environment_id = $1 AND key = $2",
        )
        .bind(environment)
        .bind(key)
        .fetch_optional(&state.db)
        .await
        .unwrap()
    }

    /// Valeur en clair d'une variable secrete (jamais affichee).
    async fn opened(state: &AppState, environment: Uuid, key: &str) -> Zeroizing<String> {
        let (_, _, sealed, _) = variable(state, environment, key)
            .await
            .expect("variable presente");
        let clear = Owner::Project { environment, key }
            .open(&state.secrets, &sealed.expect("secret scelle"))
            .expect("secret lisible pour sa ligne");
        Zeroizing::new(String::from_utf8(clear.to_vec()).unwrap())
    }

    /// URL attendue de la base `name` (PostgreSQL) avec son mot de passe
    /// application actuel.
    async fn url_of(t: &Api, id: Uuid, engine: Engine, name: &str) -> Zeroizing<String> {
        let app = t.secrets(id).await.app;
        connection_url(engine, name, &app, &shared::databases::host(name))
    }

    async fn pending_apply(t: &Api, project: Uuid, env: &str) -> bool {
        let r = send(
            &t.state,
            &t.developer.1,
            "GET",
            &format!("/api/projects/{project}/variables/status?env={env}"),
            None,
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.raw);
        r.json()["pending_apply"].as_bool().unwrap()
    }

    async fn variables_of(t: &Api, project: Uuid, env: &str) -> Reply {
        let r = send(
            &t.state,
            &t.developer.1,
            "GET",
            &format!("/api/projects/{project}/variables?env={env}"),
            None,
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.raw);
        r
    }

    fn entry(list: &Value, key: &str) -> Value {
        list.as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == key)
            .cloned()
            .unwrap_or(Value::Null)
    }

    async fn managed_count(t: &Api) -> i64 {
        count(
            &t.state,
            "SELECT count(*) FROM project_variables WHERE database_id IS NOT NULL",
        )
        .await
    }

    async fn put_var(t: &Api, project: Uuid, body: Value) -> Reply {
        send(
            &t.state,
            &t.developer.1,
            "PUT",
            &format!("/api/projects/{project}/variables?env=production"),
            Some(body),
        )
        .await
    }

    /// Valeur publique tiree a l'execution (jamais un secret litteral).
    fn public_value() -> String {
        [
            "postgres://ailleurs.example/",
            &Uuid::new_v4().simple().to_string(),
        ]
        .concat()
    }

    #[tokio::test]
    async fn link_injects_a_managed_secret_url() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, production) = t.project("web").await;
        let dev = t.developer.clone();
        let r = t.link(&dev.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let view = r.json();
        assert_eq!(view["link"]["project_id"], project.to_string());
        assert_eq!(view["link"]["environment"], "production");
        assert_eq!(view["link"]["variable"], "DATABASE_URL");

        // Secret gere, scelle pour sa ligne : l'URL du compte application.
        let (secret, managed, _, plain) = variable(&t.state, production, "DATABASE_URL")
            .await
            .expect("variable geree");
        assert!(secret && plain.is_none());
        assert_eq!(managed, Some(id));
        let url = url_of(t, id, Engine::Postgresql, "main").await;
        assert!(
            opened(&t.state, production, "DATABASE_URL").await == url,
            "URL geree differente"
        );

        // L'etat voulu rattache l'environnement.
        let sent = drain(&mut t.rx_a);
        assert!(
            sent.iter().any(|m| matches!(
                m,
                ControlToAgent::EnsureDatabase(s)
                    if s.database_id.0 == id
                        && s.link.as_ref().is_some_and(|l| l.environment_id.0 == production)
            )),
            "EnsureDatabase avec le lien attendu"
        );

        // Liste : secret sans valeur, gere par la base ; « a appliquer ».
        let r = variables_of(t, project, "production").await;
        let v = entry(&r.json(), "DATABASE_URL");
        assert_eq!(v["secret"], true);
        assert_eq!(v["value"], Value::Null);
        assert_eq!(v["inherited"], false);
        assert_eq!(v["managed_by"]["database_id"], id.to_string());
        assert_eq!(v["managed_by"]["database"], "main");
        assert!(!r.raw.contains(url.as_str()), "URL dans la liste");
        assert!(pending_apply(t, project, "production").await);

        // Deploiement : la variable part dans l'environnement resolu.
        let mut conn = t.state.db.acquire().await.unwrap();
        let env = vars::resolve_env(
            &mut conn,
            &t.state.secrets,
            project,
            production,
            "production",
        )
        .await
        .unwrap();
        drop(conn);
        assert!(
            env.iter()
                .any(|v| v.key == "DATABASE_URL" && v.value.expose() == url.as_str()),
            "variable geree absente de l'environnement resolu"
        );

        // Audit sans valeur.
        let audits = t.audits("database.link").await;
        assert_eq!(audits.len(), 1);
        let (actor, detail) = &audits[0];
        assert_eq!(*actor, Some(dev.0));
        assert_eq!(detail["database_id"], id.to_string());
        assert_eq!(detail["project_id"], project.to_string());
        assert_eq!(detail["environment"], "production");
        assert_eq!(detail["variable"], "DATABASE_URL");
        assert_eq!(detail["replaced"], false);
        let app = t.secrets(id).await.app;
        assert!(
            !detail.to_string().contains(app.as_str()),
            "mot de passe dans l'audit"
        );

        // Meme lien : rien ne change, aucun audit de plus.
        let r = t.link(&dev.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        assert_eq!(t.audits("database.link").await.len(), 1);
        assert_eq!(managed_count(t).await, 1);
    }

    #[tokio::test]
    async fn link_to_another_server_is_refused() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let b = server(&t.state, "noeud-b", Some(8)).await;
        let (project, _) = t.project_on("web", b).await;
        let r = t.link(&t.developer.1, id, project, json!({})).await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "database_other_server");
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM database_links").await,
            0
        );
        assert_eq!(managed_count(t).await, 0);
        assert!(t.audits("database.link").await.is_empty());
    }

    #[tokio::test]
    async fn link_during_a_move_is_refused() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let b = server(&t.state, "noeud-b", Some(8)).await;
        let (project, production) = t.project("web").await;
        sqlx::query(
            "UPDATE environments SET moving_from = $2, move_started_at = now() WHERE id = $1",
        )
        .bind(production)
        .bind(b)
        .execute(&t.state.db)
        .await
        .unwrap();
        let r = t.link(&t.developer.1, id, project, json!({})).await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "move_in_progress");
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM database_links").await,
            0
        );
        assert_eq!(managed_count(t).await, 0);
    }

    /// Point de revue 5 : une variable deja declaree n'est jamais ecrasee
    /// sans `replace`.
    #[tokio::test]
    async fn existing_variable_is_not_overwritten() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, production) = t.project("web").await;
        let mine = public_value();
        let r = put_var(
            t,
            project,
            json!({ "key": "DATABASE_URL", "value": mine, "secret": false }),
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let r = t.link(&t.developer.1, id, project, json!({})).await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "variable_exists");
        let (secret, managed, _, plain) = variable(&t.state, production, "DATABASE_URL")
            .await
            .unwrap();
        assert!(!secret && managed.is_none());
        assert_eq!(plain.as_deref(), Some(mine.as_str()));
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM database_links").await,
            0
        );
    }

    #[tokio::test]
    async fn replace_overwrites_and_audits() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, production) = t.project("web").await;
        let r = put_var(
            t,
            project,
            json!({ "key": "DATABASE_URL", "value": public_value(), "secret": false }),
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let r = t
            .link(&t.developer.1, id, project, json!({ "replace": true }))
            .await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let (secret, managed, _, plain) = variable(&t.state, production, "DATABASE_URL")
            .await
            .unwrap();
        assert!(secret && plain.is_none());
        assert_eq!(managed, Some(id));
        let url = url_of(t, id, Engine::Postgresql, "main").await;
        assert!(opened(&t.state, production, "DATABASE_URL").await == url);
        let audits = t.audits("database.link").await;
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].1["replaced"], true);
    }

    #[tokio::test]
    async fn managed_variable_cannot_be_edited_or_deleted() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, production) = t.project("web").await;
        let r = t.link(&t.developer.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let before = variable(&t.state, production, "DATABASE_URL").await;
        let other = json!({ "key": "OTHER", "value": public_value(), "secret": false });
        assert_eq!(put_var(t, project, other).await.status, 200);

        let refused = [
            json!({ "key": "DATABASE_URL", "value": public_value(), "secret": true }),
            json!({ "key": "DATABASE_URL", "secret": false }),
            json!({ "key": "DATABASE_URL", "previous_key": "OTHER", "secret": false }),
            json!({ "key": "RENAMED", "previous_key": "DATABASE_URL", "secret": true }),
        ];
        for body in refused {
            let r = put_var(t, project, body.clone()).await;
            assert_eq!(r.status, 409, "{body} : {}", r.raw);
            assert_eq!(r.code(), "variable_managed_by_database", "{body}");
        }
        let r = send(
            &t.state,
            &t.developer.1,
            "DELETE",
            &format!("/api/projects/{project}/variables/DATABASE_URL?env=production"),
            None,
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "variable_managed_by_database");
        assert!(variable(&t.state, production, "DATABASE_URL").await == before);
        assert!(variable(&t.state, production, "OTHER").await.is_some());
        assert!(variable(&t.state, production, "RENAMED").await.is_none());
    }

    /// Passe le projet en Compose (les arguments de build ne valent que la).
    async fn make_compose(t: &Api, project: Uuid) {
        sqlx::query(
            "UPDATE projects SET source_kind = 'git', image_ref = NULL, build_kind = 'compose', \
             build_path = 'compose.yaml', build_service = 'web' WHERE id = $1",
        )
        .bind(project)
        .execute(&t.state.db)
        .await
        .unwrap();
    }

    async fn confirm_build_arg(t: &Api, project: Uuid, variable: &str) -> Reply {
        send(
            &t.state,
            &t.developer.1,
            "PUT",
            &format!("/api/projects/{project}/build-args/DB_URL/{variable}?env=production"),
            None,
        )
        .await
    }

    async fn confirmations(t: &Api) -> i64 {
        count(&t.state, "SELECT count(*) FROM build_arg_confirmations").await
    }

    /// Q18c S1 : la variable geree ne devient jamais un argument de build
    /// (elle serait figee dans l'image, hors rotation et hors audit).
    #[tokio::test]
    async fn managed_variable_cannot_be_confirmed_as_build_arg() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, _) = t.project("web").await;
        make_compose(t, project).await;
        let r = t.link(&t.developer.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);

        let r = confirm_build_arg(t, project, "DATABASE_URL").await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "variable_managed_by_database");
        let app = t.secrets(id).await.app;
        assert!(
            !r.raw.contains(app.as_str()),
            "mot de passe dans la reponse"
        );
        assert_eq!(confirmations(t).await, 0);
        assert!(t.audits("build_arg.confirm").await.is_empty());

        // Une variable ordinaire se confirme toujours.
        let other = json!({ "key": "OTHER", "value": public_value(), "secret": true });
        assert_eq!(put_var(t, project, other).await.status, 200);
        let r = confirm_build_arg(t, project, "OTHER").await;
        assert_eq!(r.status, 200, "{}", r.raw);
    }

    /// Q18c S1 : une confirmation enregistree avant le lien ne fait pas
    /// dechiffrer la variable geree pour le build.
    #[tokio::test]
    async fn confirmation_made_before_the_link_sends_no_value_to_the_build() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, production) = t.project("web").await;
        make_compose(t, project).await;
        let r = confirm_build_arg(t, project, "DATABASE_URL").await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let r = t.link(&t.developer.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        assert_eq!(confirmations(t).await, 1);

        let sent: std::collections::HashSet<&str> = ["DATABASE_URL"].into_iter().collect();
        let mut conn = t.state.db.acquire().await.unwrap();
        let build = vars::resolve_build_vars(
            &mut conn,
            &t.state.secrets,
            project,
            production,
            "production",
            &sent,
        )
        .await
        .unwrap();
        drop(conn);
        let managed = build
            .iter()
            .find(|v| v.key == "DATABASE_URL")
            .expect("variable geree annoncee");
        assert!(
            managed.secret && managed.value.is_none(),
            "variable geree dechiffree pour le build"
        );
        let app = t.secrets(id).await.app;
        assert!(
            build.iter().all(|v| v
                .value
                .as_ref()
                .is_none_or(|x| !x.expose().contains(app.as_str()))),
            "mot de passe dans les variables du build"
        );
    }

    #[tokio::test]
    async fn dotenv_import_keeps_the_managed_variable() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, production) = t.project("web").await;
        let r = t.link(&t.developer.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let before = variable(&t.state, production, "DATABASE_URL").await;
        let path = format!("/api/projects/{project}/variables/bulk?env=production");
        let bulk = |content: String| {
            send(
                &t.state,
                &t.developer.1,
                "PUT",
                &path,
                Some(json!({ "content": content })),
            )
        };

        // Citee par le contenu : laissee intacte, et signalee.
        let r = bulk(format!("FOO=1\nDATABASE_URL={}\n", public_value())).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let list = r.json();
        assert_eq!(
            entry(&list, "DATABASE_URL")["warnings"],
            json!(["managed_by_database"])
        );
        assert_eq!(entry(&list, "FOO")["value"], "1");
        assert!(variable(&t.state, production, "DATABASE_URL").await == before);
        let audit = t.audits("variable.bulk").await;
        assert_eq!(
            audit.last().unwrap().1["kept_managed"],
            json!(["DATABASE_URL"])
        );

        // Absente du contenu : jamais supprimee.
        let r = bulk("FOO=2\n".to_owned()).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        assert!(variable(&t.state, production, "DATABASE_URL").await == before);
        assert_eq!(entry(&r.json(), "DATABASE_URL")["warnings"], Value::Null);
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM database_links").await,
            1
        );
    }

    /// Point de revue 5 : une globale du meme nom ne masque pas la variable
    /// geree (la variable du projet l'emporte).
    #[tokio::test]
    async fn global_of_the_same_name_does_not_shadow_it() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, production) = t.project("web").await;
        let r = send(
            &t.state,
            &t.owner.1,
            "POST",
            "/api/variables",
            Some(json!({
                "key": "DATABASE_URL",
                "value": public_value(),
                "secret": false,
                "environments": ["production"],
                "all_projects": true,
            })),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
        let r = t.link(&t.developer.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let url = url_of(t, id, Engine::Postgresql, "main").await;
        let mut conn = t.state.db.acquire().await.unwrap();
        let env = vars::resolve_env(
            &mut conn,
            &t.state.secrets,
            project,
            production,
            "production",
        )
        .await
        .unwrap();
        let found: Vec<_> = env.iter().filter(|v| v.key == "DATABASE_URL").collect();
        assert_eq!(found.len(), 1);
        assert!(
            found[0].value.expose() == url.as_str(),
            "la globale masque la variable geree"
        );
        let r = variables_of(t, project, "production").await;
        let v = entry(&r.json(), "DATABASE_URL");
        assert_eq!(v["inherited"], false);
        assert_eq!(v["managed_by"]["database"], "main");
    }

    /// Point de revue 5 et I11 : creer un environnement ne recopie jamais la
    /// variable geree de la source.
    #[tokio::test]
    async fn new_environment_does_not_copy_a_managed_variable() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, _) = t.project("web").await;
        let r = t.link(&t.developer.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let secret = [public_value(), "-s".to_owned()].concat();
        let r = put_var(
            t,
            project,
            json!({ "key": "API_KEY", "value": secret, "secret": true }),
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let r = send(
            &t.state,
            &t.owner.1,
            "POST",
            &format!("/api/projects/{project}/environments"),
            Some(json!({ "name": "staging", "server_id": t.a, "copy_secrets": true })),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
        let body = r.json();
        assert_eq!(body["not_copied_managed"], json!(["DATABASE_URL"]));
        assert_eq!(body["secrets_to_provide"], json!([]));
        let staging = Uuid::parse_str(body["environment"]["id"].as_str().unwrap()).unwrap();
        assert!(variable(&t.state, staging, "DATABASE_URL").await.is_none());
        assert!(variable(&t.state, staging, "API_KEY").await.is_some());
        assert_eq!(managed_count(t).await, 1);
    }

    #[tokio::test]
    async fn rotation_rewrites_the_variable_and_queues_a_redeploy() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, production) = t.project("web").await;
        let dev = t.developer.clone();
        let r = t.link(&dev.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        let old = opened(&t.state, production, "DATABASE_URL").await;
        drain(&mut t.rx_a);

        let r = send(
            &t.state,
            &dev.1,
            "POST",
            &format!("/api/databases/{id}/rotate"),
            None,
        )
        .await;
        assert_eq!(r.status, 202, "{}", r.raw);
        let op = Uuid::parse_str(r.json()["op_id"].as_str().unwrap()).unwrap();
        // Pas encore accusee : la variable garde l'ancienne URL.
        assert!(opened(&t.state, production, "DATABASE_URL").await == old);

        on_agent_message(
            &t.state,
            ServerId(t.a),
            AgentToControl::DatabaseOpResult {
                op_id: op,
                database_id: DatabaseId(id),
                ok: true,
                message: None,
            },
        )
        .await;
        let url = url_of(t, id, Engine::Postgresql, "main").await;
        let now = opened(&t.state, production, "DATABASE_URL").await;
        assert!(now == url, "variable geree non reecrite");
        assert!(now != old, "variable geree inchangee");
        let (_, managed, _, _) = variable(&t.state, production, "DATABASE_URL")
            .await
            .unwrap();
        assert_eq!(managed, Some(id));
        assert!(pending_apply(t, project, "production").await);
        let queued: Vec<Option<Uuid>> = sqlx::query_scalar(
            "SELECT created_by FROM deployments WHERE environment_id = $1 \
             AND trigger = 'manual' AND status = 'queued'",
        )
        .bind(production)
        .fetch_all(&t.state.db)
        .await
        .unwrap();
        assert_eq!(queued, [Some(dev.0)]);
    }

    #[tokio::test]
    async fn unlink_removes_the_variable_and_pushes_the_unlinked_spec() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, production) = t.project("web").await;
        let dev = t.developer.clone();
        let r = t.link(&dev.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        drain(&mut t.rx_a);
        let path = format!("/api/databases/{id}/link");

        let r = send(&t.state, &dev.1, "DELETE", &path, None).await;
        assert_eq!(r.status, 204, "{}", r.raw);
        assert!(
            variable(&t.state, production, "DATABASE_URL")
                .await
                .is_none()
        );
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM database_links").await,
            0
        );
        let sent = drain(&mut t.rx_a);
        assert!(
            sent.iter().any(|m| matches!(
                m,
                ControlToAgent::EnsureDatabase(s) if s.database_id.0 == id && s.link.is_none()
            )),
            "EnsureDatabase sans lien attendu"
        );
        let audits = t.audits("database.unlink").await;
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].0, Some(dev.0));
        assert_eq!(audits[0].1["variable"], "DATABASE_URL");
        assert_eq!(audits[0].1["environment"], "production");
        assert!(pending_apply(t, project, "production").await);
        let r = send(
            &t.state,
            &dev.1,
            "GET",
            &format!("/api/databases/{id}"),
            None,
        )
        .await;
        assert_eq!(r.json()["link"], Value::Null);

        // Deja deliee : rien ne change.
        let r = send(&t.state, &dev.1, "DELETE", &path, None).await;
        assert_eq!(r.status, 204, "{}", r.raw);
        assert_eq!(t.audits("database.unlink").await.len(), 1);
        // Base conservee (D10), de nouveau reliable.
        assert!(t.exists(id).await);
        let r = t.link(&dev.1, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
    }

    #[tokio::test]
    async fn create_with_link_links_in_the_same_transaction() {
        let t = &mut api().await;
        let (project, production) = t.project("web").await;
        let b = server(&t.state, "noeud-b", Some(8)).await;
        let (shop, _) = t.project_on("shop", b).await;
        let create = |name: &str, engine: &str, version: &str, link: Value| {
            send(
                &t.state,
                &t.developer.1,
                "POST",
                "/api/databases",
                Some(json!({
                    "name": name, "engine": engine, "version": version,
                    "server_id": t.a, "storage_gb": 10, "link": link,
                })),
            )
        };
        let r = create(
            "main",
            "postgresql",
            "17",
            json!({ "project_id": project, "environment": "production" }),
        )
        .await;
        assert_eq!(r.status, 202, "{}", r.raw);
        let id = Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap();
        assert_eq!(r.json()["link"]["variable"], "DATABASE_URL");
        let url = url_of(t, id, Engine::Postgresql, "main").await;
        assert!(opened(&t.state, production, "DATABASE_URL").await == url);
        assert_eq!(t.audits("database.create").await.len(), 1);
        assert_eq!(t.audits("database.link").await.len(), 1);

        // Redis : `REDIS_URL` par defaut.
        let r = create(
            "cache",
            "redis",
            "8",
            json!({ "project_id": project, "environment": "production" }),
        )
        .await;
        assert_eq!(r.status, 202, "{}", r.raw);
        assert_eq!(r.json()["link"]["variable"], "REDIS_URL");

        // Lien refuse : la base n'est pas creee non plus.
        let r = create(
            "second",
            "postgresql",
            "17",
            json!({ "project_id": shop, "environment": "production" }),
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "database_other_server");
        assert_eq!(count(&t.state, "SELECT count(*) FROM databases").await, 2);
        assert_eq!(t.audits("database.create").await.len(), 2);
        assert_eq!(t.audits("database.link").await.len(), 2);
    }

    /// M8 : ops (`Variables` lecture seulement) ne relie ni ne delie.
    #[tokio::test]
    async fn ops_cannot_link_or_unlink() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, _) = t.project("web").await;
        let path = format!("/api/databases/{id}/link");
        let r = t.link(&t.ops.1, id, project, json!({})).await;
        assert_eq!(r.status, 403, "{}", r.raw);
        assert_eq!(r.code(), "link_forbidden");
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM database_links").await,
            0
        );
        assert_eq!(managed_count(t).await, 0);

        // Proprietaire, admin et developpeur : 2xx.
        for session in [&t.owner, &t.admin, &t.developer] {
            let r = t.link(&session.1, id, project, json!({})).await;
            assert_eq!(r.status, 200, "{}", r.raw);
            let r = t.link(&t.ops.1, id, project, json!({})).await;
            assert_eq!(r.status, 403, "{}", r.raw);
            let r = send(&t.state, &t.ops.1, "DELETE", &path, None).await;
            assert_eq!(r.status, 403, "{}", r.raw);
            assert_eq!(r.code(), "link_forbidden");
            assert_eq!(
                count(&t.state, "SELECT count(*) FROM database_links").await,
                1
            );
            let r = send(&t.state, &session.1, "DELETE", &path, None).await;
            assert_eq!(r.status, 204, "{}", r.raw);
        }
        assert!(
            t.audits("database.link")
                .await
                .iter()
                .all(|(a, _)| *a != Some(t.ops.0))
        );
        assert!(
            t.audits("database.unlink")
                .await
                .iter()
                .all(|(a, _)| *a != Some(t.ops.0))
        );
    }

    #[tokio::test]
    async fn ops_cannot_create_with_link() {
        let t = &mut api().await;
        let (project, _) = t.project("web").await;
        let body = |name: &str, link: Option<Value>| {
            let mut b = json!({
                "name": name, "engine": "postgresql", "version": "17",
                "server_id": t.a, "storage_gb": 10,
            });
            if let Some(l) = link {
                b["link"] = l;
            }
            Some(b)
        };
        let link = json!({ "project_id": project, "environment": "production" });
        let r = send(
            &t.state,
            &t.ops.1,
            "POST",
            "/api/databases",
            body("main", Some(link.clone())),
        )
        .await;
        assert_eq!(r.status, 403, "{}", r.raw);
        assert_eq!(r.code(), "link_forbidden");
        assert_eq!(count(&t.state, "SELECT count(*) FROM databases").await, 0);
        assert!(t.audits("database.create").await.is_empty());
        // Sans lien, ops cree (D1).
        let r = send(
            &t.state,
            &t.ops.1,
            "POST",
            "/api/databases",
            body("main", None),
        )
        .await;
        assert_eq!(r.status, 202, "{}", r.raw);
        // Proprietaire, admin et developpeur : creation reliee.
        for (i, session) in [&t.owner, &t.admin, &t.developer].into_iter().enumerate() {
            let name = format!("db-{i}");
            let l = json!({ "project_id": project, "environment": "production",
                            "variable": format!("DB_{i}_URL") });
            let r = send(
                &t.state,
                &session.1,
                "POST",
                "/api/databases",
                body(&name, Some(l)),
            )
            .await;
            assert_eq!(r.status, 202, "{}", r.raw);
        }
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM database_links").await,
            3
        );
    }

    #[tokio::test]
    async fn viewer_cannot_link() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let (project, _) = t.project("web").await;
        let viewer = t.viewer.1.clone();
        let r = t.link(&viewer, id, project, json!({})).await;
        assert_eq!(r.status, 403, "{}", r.raw);
        assert_eq!(r.code(), "forbidden");
        let r = send(
            &t.state,
            &viewer,
            "DELETE",
            &format!("/api/databases/{id}/link"),
            None,
        )
        .await;
        assert_eq!(r.status, 403, "{}", r.raw);
        assert_eq!(r.code(), "forbidden");
        let r = send(
            &t.state,
            &viewer,
            "POST",
            "/api/databases",
            Some(json!({
                "name": "other", "engine": "redis", "version": "8", "server_id": t.a,
                "storage_gb": 10, "link": { "project_id": project, "environment": "production" },
            })),
        )
        .await;
        assert_eq!(r.status, 403, "{}", r.raw);
        assert_eq!(r.code(), "forbidden");
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM database_links").await,
            0
        );
        assert_eq!(count(&t.state, "SELECT count(*) FROM databases").await, 1);
    }

    #[tokio::test]
    async fn link_refusals_have_fixed_codes() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        let other = t.create("other", "redis", "8").await;
        let (project, _) = t.project("web").await;
        let (shop, _) = t.project("shop").await;
        let dev = t.developer.1.clone();

        let cases = [
            (
                id,
                project,
                json!({ "variable": "database-url" }),
                422,
                "invalid_variable",
            ),
            (
                id,
                project,
                json!({ "environment": "nope" }),
                404,
                "environment_not_found",
            ),
            (id, Uuid::new_v4(), json!({}), 404, "not_found"),
            (
                Uuid::new_v4(),
                project,
                json!({}),
                404,
                "database_not_found",
            ),
        ];
        for (db, p, extra, status, code) in cases {
            let r = t.link(&dev, db, p, extra).await;
            assert_eq!(r.status, status, "{code} : {}", r.raw);
            assert_eq!(r.code(), code);
        }

        let r = t.link(&dev, id, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);
        // Deja reliee : ailleurs, ou sous une autre variable.
        for (p, extra) in [
            (shop, json!({})),
            (project, json!({ "variable": "MAIN_URL" })),
        ] {
            let r = t.link(&dev, id, p, extra).await;
            assert_eq!(r.status, 409, "{}", r.raw);
            assert_eq!(r.code(), "already_linked");
        }
        // Variable geree par une autre base.
        let r = t
            .link(
                &dev,
                other,
                project,
                json!({ "variable": "DATABASE_URL", "replace": true }),
            )
            .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "variable_managed_by_database");
        let r = t.link(&dev, other, project, json!({})).await;
        assert_eq!(r.status, 200, "{}", r.raw);

        // Operation en attente (D15) : ni lien ni delien.
        let r = send(
            &t.state,
            &dev,
            "POST",
            &format!("/api/databases/{id}/rotate"),
            None,
        )
        .await;
        assert_eq!(r.status, 202, "{}", r.raw);
        let op = Uuid::parse_str(r.json()["op_id"].as_str().unwrap()).unwrap();
        let r = send(
            &t.state,
            &dev,
            "DELETE",
            &format!("/api/databases/{id}/link"),
            None,
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "op_pending");
        ops::on_op_result(&t.state, t.a, op, id, false, None)
            .await
            .unwrap();
        let r = send(
            &t.state,
            &dev,
            "DELETE",
            &format!("/api/databases/{id}/link"),
            None,
        )
        .await;
        assert_eq!(r.status, 204, "{}", r.raw);
        let r = send(
            &t.state,
            &dev,
            "POST",
            &format!("/api/databases/{id}/restart"),
            None,
        )
        .await;
        assert_eq!(r.status, 202, "{}", r.raw);
        let r = t.link(&dev, id, project, json!({})).await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "op_pending");
    }

    /// 8 bases au plus par environnement (`MAX_DATABASE_NETWORKS`) : la
    /// neuvieme est refusee ; les reseaux du deploiement sont sans doublon.
    #[tokio::test]
    async fn ninth_link_is_refused() {
        let t = &mut api().await;
        let (project, production) = t.project("web").await;
        let dev = t.developer.1.clone();
        let mut ids = Vec::new();
        for n in 1..=9 {
            let id = t.create(&format!("cache{n}"), "redis", "8").await;
            let r = t
                .link(
                    &dev,
                    id,
                    project,
                    json!({ "variable": format!("REDIS_{n}_URL") }),
                )
                .await;
            if n <= link::MAX_LINKS {
                assert_eq!(r.status, 200, "{n} : {}", r.raw);
                ids.push(id);
            } else {
                assert_eq!(r.status, 409, "{}", r.raw);
                assert_eq!(r.code(), "too_many_databases");
            }
        }
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM database_links").await,
            8
        );
        let mut conn = t.state.db.acquire().await.unwrap();
        let networks = link::database_networks(&mut conn, production)
            .await
            .unwrap();
        ids.sort();
        assert_eq!(
            networks,
            ids.into_iter().map(DatabaseId).collect::<Vec<_>>()
        );
    }

    /// Revue Q11, M1 : un chiffre illisible fait echouer la revelation avant
    /// le commit ; aucun audit `reveal` n'est enregistre.
    #[tokio::test]
    async fn unreadable_password_reveals_nothing_and_commits_nothing() {
        let t = &mut api().await;
        let id = t.create("main", "postgresql", "17").await;
        sqlx::query("UPDATE databases SET app_password_sealed = '\\x00' WHERE id = $1")
            .bind(id)
            .execute(&t.state.db)
            .await
            .unwrap();
        let r = t.reveal(&t.developer.1, id, reveal_body(&PASSWORD)).await;
        assert_eq!(r.status, 500, "{}", r.code());
        assert!(t.audits("database.credentials.reveal").await.is_empty());
        assert!(t.audits("database.credentials.failure").await.is_empty());
    }
}

/// Creation automatique a la creation du projet (tache 15, D11).
mod auto_creation {
    use super::*;

    /// Corps de `POST /api/projects` : projet image sur `server`, champs de
    /// `extra` en plus.
    fn project_body(name: &str, server: Uuid, extra: Value) -> Value {
        let mut body = json!({
            "name": name,
            "source": { "type": "image", "image": "ghcr.io/acme/app:1" },
            "internal_port": 8080,
            "server_id": server,
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    }

    async fn create_project(
        t: &Api,
        session: &(String, String),
        name: &str,
        server: Uuid,
        extra: Value,
    ) -> Reply {
        sqlx::query(
            "UPDATE servers SET public_ipv4 = '198.51.100.9'::inet \
             WHERE id = $1 AND public_ipv4 IS NULL",
        )
        .bind(server)
        .execute(&t.state.db)
        .await
        .unwrap();
        send(
            &t.state,
            session,
            "POST",
            "/api/projects",
            Some(project_body(name, server, extra)),
        )
        .await
    }

    async fn projects(t: &Api) -> i64 {
        count(&t.state, "SELECT count(*) FROM projects").await
    }

    async fn databases(t: &Api) -> i64 {
        count(&t.state, "SELECT count(*) FROM databases").await
    }

    fn postgres() -> Value {
        json!({ "databases": [{ "engine": "postgresql", "variable": "DATABASE_URL" }] })
    }

    #[tokio::test]
    async fn project_with_expected_postgres_creates_and_links_it() {
        let t = &mut api().await;
        let dev = t.developer.clone();
        let r = create_project(t, &dev.1, "web", t.a, postgres()).await;
        assert_eq!(r.status, 201, "{}", r.raw);
        let body = r.json();
        let project = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
        assert_eq!(body["name"], "web");
        let list = body["databases"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let db = &list[0];
        let id = Uuid::parse_str(db["id"].as_str().unwrap()).unwrap();
        assert_eq!(db["name"], "web-db");
        assert_eq!(db["engine"], "postgresql");
        // Version par defaut : la plus recente du catalogue.
        assert_eq!(db["version"], Engine::Postgresql.versions()[0].version);
        assert_eq!(db["storage_gb"], 10);
        assert_eq!(db["server"]["id"], t.a.to_string());
        assert_eq!(db["auto_created"], true);
        assert_eq!(db["state"], "creating");
        assert_eq!(db["link"]["project_id"], project.to_string());
        assert_eq!(db["link"]["environment"], "production");
        assert_eq!(db["link"]["variable"], "DATABASE_URL");

        // Variable secrete geree de la production.
        let managed: Option<Uuid> = sqlx::query_scalar(
            "SELECT v.database_id FROM project_variables v \
             JOIN environments e ON e.id = v.environment_id \
             WHERE e.project_id = $1 AND e.name = 'production' AND v.key = 'DATABASE_URL' \
               AND v.secret",
        )
        .bind(project)
        .fetch_one(&t.state.db)
        .await
        .unwrap();
        assert_eq!(managed, Some(id));

        // Aucun mot de passe dans la reponse ni dans les audits.
        let secrets = t.secrets(id).await;
        assert!(!r.raw.contains(secrets.app.as_str()));
        assert!(!r.raw.contains(secrets.admin.as_str()));

        let created = t.audits("database.create").await;
        assert_eq!(created.len(), 1);
        let (actor, detail) = &created[0];
        assert_eq!(*actor, Some(dev.0));
        assert_eq!(detail["auto"], true);
        assert_eq!(detail["auto_created"], true);
        assert_eq!(detail["project_id"], project.to_string());
        assert_eq!(detail["database_id"], id.to_string());
        let linked = t.audits("database.link").await;
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].1["variable"], "DATABASE_URL");
        for (_, d) in created.iter().chain(linked.iter()) {
            assert!(!d.to_string().contains(secrets.app.as_str()));
        }

        // Apres le commit, l'etat voulu part a l'agent, avec le lien.
        let sent = drain(&mut t.rx_a);
        assert!(
            sent.iter().any(|m| matches!(
                m,
                ControlToAgent::EnsureDatabase(s) if s.database_id.0 == id && s.link.is_some()
            )),
            "EnsureDatabase relie attendu"
        );
    }

    #[tokio::test]
    async fn two_engines_get_distinct_names_and_variables() {
        let t = &mut api().await;
        let dev = t.developer.clone();
        let r = create_project(
            t,
            &dev.1,
            "shop",
            t.a,
            json!({ "databases": [
                { "engine": "postgresql", "version": "16", "variable": "DATABASE_URL" },
                { "engine": "redis", "variable": "REDIS_URL" },
            ] }),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
        let list = r.json()["databases"].as_array().unwrap().clone();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["name"], "shop-db");
        assert_eq!(list[0]["version"], "16");
        assert_eq!(list[0]["link"]["variable"], "DATABASE_URL");
        assert_eq!(list[1]["name"], "shop-db-2");
        assert_eq!(list[1]["engine"], "redis");
        assert_eq!(list[1]["link"]["variable"], "REDIS_URL");
    }

    #[tokio::test]
    async fn own_database_sends_the_variable_and_creates_nothing() {
        let t = &mut api().await;
        let dev = t.developer.clone();
        // « J'utilise ma propre base » : la variable part dans `variables`.
        let value = [
            "postgres://ailleurs.example/",
            &Uuid::new_v4().simple().to_string(),
        ]
        .concat();
        let r = create_project(
            t,
            &dev.1,
            "web",
            t.a,
            json!({
                "variables": [{ "key": "DATABASE_URL", "value": value, "secret": true }],
                "databases": [],
            }),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
        assert_eq!(r.json()["databases"], json!([]));
        assert_eq!(databases(t).await, 0);
        let managed: Option<Uuid> = sqlx::query_scalar(
            "SELECT database_id FROM project_variables WHERE key = 'DATABASE_URL'",
        )
        .fetch_one(&t.state.db)
        .await
        .unwrap();
        assert_eq!(managed, None);
        assert!(drain(&mut t.rx_a).is_empty());
    }

    #[tokio::test]
    async fn variable_in_both_lists_is_refused() {
        let t = &mut api().await;
        let dev = t.developer.clone();
        let value = [
            "postgres://ailleurs.example/",
            &Uuid::new_v4().simple().to_string(),
        ]
        .concat();
        let r = create_project(
            t,
            &dev.1,
            "web",
            t.a,
            json!({
                "variables": [{ "key": "DATABASE_URL", "value": value, "secret": true }],
                "databases": [{ "engine": "postgresql", "variable": "DATABASE_URL" }],
            }),
        )
        .await;
        assert_eq!(r.status, 422, "{}", r.raw);
        assert_eq!(r.code(), "database_variable_conflict");
        assert_eq!(projects(t).await, 0);
        assert_eq!(databases(t).await, 0);
    }

    #[tokio::test]
    async fn database_list_refusals_have_fixed_codes() {
        let t = &mut api().await;
        let dev = t.developer.clone();
        let cases =
            [
                (
                    json!([{ "engine": "couchdb", "variable": "DATABASE_URL" }]),
                    422,
                    "unknown_engine",
                ),
                (
                    json!([{ "engine": "postgresql", "version": "9", "variable": "DATABASE_URL" }]),
                    422,
                    "unknown_version",
                ),
                (
                    json!([{ "engine": "postgresql", "variable": "database-url" }]),
                    422,
                    "invalid_variable",
                ),
                (
                    json!([
                        { "engine": "postgresql", "variable": "DATABASE_URL" },
                        { "engine": "mysql", "variable": "DATABASE_URL" },
                    ]),
                    422,
                    "validation_failed",
                ),
                (
                    json!((0..6)
                    .map(|i| json!({ "engine": "redis", "variable": format!("REDIS_{i}_URL") }))
                    .collect::<Vec<_>>()),
                    422,
                    "validation_failed",
                ),
                (
                    json!([{ "engine": "postgresql", "variable": "DATABASE_URL", "size": 10 }]),
                    422,
                    "validation_failed",
                ),
            ];
        for (list, status, code) in cases {
            let r = create_project(t, &dev.1, "web", t.a, json!({ "databases": list })).await;
            assert_eq!(r.status, status, "{list} : {}", r.raw);
            assert_eq!(r.code(), code, "{list}");
        }
        assert_eq!(projects(t).await, 0);
        assert_eq!(databases(t).await, 0);
    }

    #[tokio::test]
    async fn role_without_databases_write_creates_nothing() {
        let t = &mut api().await;
        let viewer = t.viewer.clone();
        let ops = t.ops.clone();
        let r = create_project(t, &viewer.1, "web", t.a, postgres()).await;
        assert_eq!(r.status, 403, "{}", r.raw);
        assert_eq!(r.code(), "forbidden");
        let r = create_project(t, &ops.1, "web", t.a, postgres()).await;
        assert_eq!(r.status, 403, "{}", r.raw);
        assert_eq!(projects(t).await, 0);
        assert_eq!(databases(t).await, 0);
        assert!(t.audits("database.create").await.is_empty());
    }

    #[tokio::test]
    async fn agent_outdated_rolls_back_the_project() {
        let t = &mut api().await;
        let old = server(&t.state, "noeud-v7", Some(7)).await;
        let never = server(&t.state, "noeud-jamais", None).await;
        let dev = t.developer.clone();
        for s in [old, never] {
            let r = create_project(t, &dev.1, "web", s, postgres()).await;
            assert_eq!(r.status, 409, "{}", r.raw);
            assert_eq!(r.code(), "agent_outdated");
        }
        assert_eq!(projects(t).await, 0);
        assert_eq!(databases(t).await, 0);
        assert_eq!(
            count(&t.state, "SELECT count(*) FROM project_variables").await,
            0
        );
        assert!(t.audits("project.create").await.is_empty());
        assert!(t.audits("database.create").await.is_empty());
        // Sans base demandee, le meme serveur accepte le projet.
        let r = create_project(t, &dev.1, "web", old, json!({})).await;
        assert_eq!(r.status, 201, "{}", r.raw);
    }

    #[tokio::test]
    async fn no_server_for_production_creates_nothing() {
        let (state, _pg) = common::state().await;
        let dev = login(&state, "developer").await;
        let r = send(
            &state,
            &dev.1,
            "POST",
            "/api/projects",
            Some(json!({
                "name": "web",
                "source": { "type": "image", "image": "ghcr.io/acme/app:1" },
                "databases": [{ "engine": "postgresql", "variable": "DATABASE_URL" }],
            })),
        )
        .await;
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "no_server");
        assert_eq!(count(&state, "SELECT count(*) FROM projects").await, 0);
    }

    #[tokio::test]
    async fn auto_name_for_reserved_or_numeric_project() {
        let t = &mut api().await;
        let dev = t.developer.clone();
        for (project, expected) in [("pg", "app-pg-db"), ("9lives", "db-9lives-db")] {
            let r = create_project(t, &dev.1, project, t.a, postgres()).await;
            assert_eq!(r.status, 201, "{}", r.raw);
            assert_eq!(r.json()["databases"][0]["name"], expected);
        }
    }

    /// Q18c S2 : un nom de projet long qui ferait finir le nom derive en
    /// `-r<n>` (alias d'un replica) donne un autre nom, sans echec.
    #[tokio::test]
    async fn auto_name_never_takes_a_replica_alias() {
        let t = &mut api().await;
        let dev = t.developer.clone();
        let project = format!("{}-r1", "a".repeat(25));
        let r = create_project(t, &dev.1, &project, t.a, postgres()).await;
        assert_eq!(r.status, 201, "{}", r.raw);
        let name = r.json()["databases"][0]["name"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(shared::databases::valid_name(&name), "{name}");
        assert!(!name.ends_with("-r1"), "{name}");
    }

    #[tokio::test]
    async fn name_suffix_when_web_db_exists() {
        let t = &mut api().await;
        t.create("web-db", "postgresql", "17").await;
        let dev = t.developer.clone();
        let r = create_project(t, &dev.1, "web", t.a, postgres()).await;
        assert_eq!(r.status, 201, "{}", r.raw);
        assert_eq!(r.json()["databases"][0]["name"], "web-db-2");
    }

    #[tokio::test]
    async fn project_without_databases_answers_an_empty_list() {
        let t = &mut api().await;
        let dev = t.developer.clone();
        let r = create_project(t, &dev.1, "web", t.a, json!({})).await;
        assert_eq!(r.status, 201, "{}", r.raw);
        assert_eq!(r.json()["databases"], json!([]));
        assert!(r.json()["environments"].is_array());
    }
}

/// « Relancer » (`POST /api/databases/{id}/ops/retry`, tache 18) : ecriture
/// (le lecteur est refuse), meme `op_id` renvoye, refus nommes sans
/// operation, trop tot ou agent hors ligne.
#[tokio::test]
async fn retry_resends_the_pending_op() {
    let t = &mut api().await;
    let id = t.create("main", "postgresql", "17").await;
    let path = format!("/api/databases/{id}/ops/retry");
    let dev = t.developer.1.clone();

    let r = send(&t.state, &dev, "POST", &path, None).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "no_pending_op");

    let r = send(
        &t.state,
        &dev,
        "POST",
        &format!("/api/databases/{id}/restart"),
        None,
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(r.json()["pending_op"], "restart");
    assert!(r.json()["pending_op_since"].is_string(), "{}", r.raw);
    assert!(r.json()["pending_op_sent_at"].is_string(), "{}", r.raw);
    let op: Uuid = sqlx::query_scalar("SELECT id FROM database_ops WHERE database_id = $1")
        .bind(id)
        .fetch_one(&t.state.db)
        .await
        .unwrap();
    drain(&mut t.rx_a);

    // Envoyee a l'instant : trop tot.
    let r = send(&t.state, &dev, "POST", &path, None).await;
    assert_eq!(r.status, 429, "{}", r.raw);
    assert_eq!(r.code(), "retry_too_soon");
    assert!(drain(&mut t.rx_a).is_empty());

    // Lecteur : refuse avant tout.
    let r = send(&t.state, &t.viewer.1.clone(), "POST", &path, None).await;
    assert_eq!(r.status, 403, "{}", r.raw);

    // Une minute plus tard : renvoyee avec le meme `op_id`, auditee.
    let back = "UPDATE database_ops SET last_sent_at = last_sent_at - interval '1 minute'";
    sqlx::query(back).execute(&t.state.db).await.unwrap();
    let r = send(&t.state, &dev, "POST", &path, None).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(r.json()["pending_op"], "restart");
    let sent: Vec<Uuid> = drain(&mut t.rx_a)
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::DatabaseOp { op_id, .. } => Some(*op_id),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [op]);
    let audits = t.audits("database.op.retry").await;
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].0, Some(t.developer.0));
    assert_eq!(audits[0].1["op_id"], json!(op));
    assert_eq!(audits[0].1["name"], "main");
    assert_eq!(audits[0].1["kind"], "restart");

    // Agent hors ligne : refuse, l'operation repartira a la reconnexion.
    sqlx::query(back).execute(&t.state.db).await.unwrap();
    t.state.agents.disconnect(ServerId(t.a));
    let r = send(&t.state, &dev, "POST", &path, None).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "agent_offline");

    // Agent connecte mais trop ancien (revue Q18a, M6).
    let _old_agent = t.state.agents.attach_channel_as(ServerId(t.a), 7, None);
    let r = send(&t.state, &dev, "POST", &path, None).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "agent_outdated");
    assert_eq!(t.audits("database.op.retry").await.len(), 1);

    // Base inconnue.
    let r = send(
        &t.state,
        &dev,
        "POST",
        &format!("/api/databases/{}/ops/retry", Uuid::new_v4()),
        None,
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
}
