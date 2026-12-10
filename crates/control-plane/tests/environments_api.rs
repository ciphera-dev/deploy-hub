//! API des environnements d'un projet (v0.2, tranche 2, tache 6) :
//! `GET|POST /api/projects/{id}/environments`,
//! `PATCH /api/projects/{id}/environments/{env}`, et `server_id` a la
//! creation d'un projet. Droits D5 (creer, changer de branche :
//! `Projects:Write`), copie des secrets D3 (`Variables:Admin`, auditee sans
//! valeur), plafonds des variables, domaine genere et routes du serveur
//! choisi, controle d'acces objet (environnement d'un autre projet).
//! PostgreSQL requis (voir `common::database`).

mod common;

use std::sync::LazyLock;
use std::time::Duration;

use common::api::{Req, call};
use control_plane::auth::password;
use control_plane::domain::variables::Owner;
use control_plane::state::AppState;
use proto::ControlToAgent;
use serde_json::{Value, json};
use shared::ids::ServerId;
use uuid::Uuid;

static PASSWORD: LazyLock<String> = LazyLock::new(|| format!("essai-{}", Uuid::new_v4().simple()));

async fn user(state: &AppState, email: &str, role: &str) {
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) \
         VALUES ($1, $2, $3, $4, 'Test', now())",
    )
    .bind(Uuid::new_v4())
    .bind(email)
    .bind(password::hash(&PASSWORD).unwrap())
    .bind(role)
    .execute(&state.db)
    .await
    .unwrap();
}

/// Session ouverte : (cookie, jeton CSRF).
async fn login(state: &AppState, role: &str) -> (String, String) {
    let email = format!("{role}-{}@example.com", Uuid::new_v4().simple());
    user(state, &email, role).await;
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
    (r.token(), r.csrf())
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

/// Serveur distant `name`, avec son IPv4 publique s'il y en a une.
async fn add_server(state: &AppState, name: &str, ipv4: Option<&str>) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint, public_ipv4) \
         VALUES ($1, $2, 'remote', 'node', $1::text, $3::inet)",
    )
    .bind(id)
    .bind(name)
    .bind(ipv4)
    .execute(&state.db)
    .await
    .unwrap();
    id
}

/// Projet Git `name` (branche de production `main`, service sur le port
/// 8080) cree par l'API ; renvoie son identifiant.
async fn git_project(state: &AppState, session: &(String, String), name: &str) -> String {
    let r = send(
        state,
        session,
        "POST",
        "/api/projects",
        Some(json!({
            "name": name,
            "source": { "type": "git", "repository": "acme/app", "branch": "main" },
            "build": { "kind": "railpack" },
            // Port du service : une route n'est servie qu'avec lui.
            "internal_port": 8080
        })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    r.json()["id"].as_str().unwrap().to_string()
}

fn staging(server: Uuid, branch: &str) -> Value {
    json!({ "name": "staging", "server_id": server, "branch": branch })
}

async fn environment_id(state: &AppState, project: &str, name: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT id FROM environments WHERE project_id = $1::uuid AND name = $2")
        .bind(project)
        .bind(name)
        .fetch_optional(&state.db)
        .await
        .unwrap()
}

/// Valeur secrete tiree a l'execution (`len` caracteres hexadecimaux).
fn random_value(len: usize) -> String {
    let mut out = String::with_capacity(len + 32);
    while out.len() < len {
        out.push_str(&Uuid::new_v4().simple().to_string());
    }
    out.truncate(len);
    out
}

/// Secret `key` ecrit directement dans l'environnement (chiffre pour sa
/// ligne, comme le fait l'API des variables).
async fn add_secret(state: &AppState, environment: Uuid, key: &str, value: &str) {
    let sealed = Owner::Project { environment, key }
        .seal(&state.secrets, value.as_bytes())
        .unwrap();
    sqlx::query(
        "INSERT INTO project_variables (id, environment_id, key, secret, value_sealed, updated_at) \
         VALUES ($1, $2, $3, true, $4, now())",
    )
    .bind(Uuid::new_v4())
    .bind(environment)
    .bind(key)
    .bind(sealed)
    .execute(&state.db)
    .await
    .unwrap();
}

/// Lignes d'audit `action` : details.
async fn audits(state: &AppState, action: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT detail FROM audit_events WHERE action = $1 ORDER BY at")
        .bind(action)
        .fetch_all(&state.db)
        .await
        .unwrap()
}

/// Derniere table des routes recue par l'agent (les autres ordres sont
/// ignores).
async fn routed_hosts(agent: &mut tokio::sync::mpsc::Receiver<ControlToAgent>) -> Vec<String> {
    let mut last = None;
    loop {
        let msg = match tokio::time::timeout(Duration::from_millis(500), agent.recv()).await {
            Ok(Some(msg)) => msg,
            _ => break,
        };
        if let ControlToAgent::ApplyRoutes(routes) = msg {
            last = Some(routes.into_iter().map(|r| r.host).collect::<Vec<_>>());
        }
    }
    last.expect("table des routes envoyee a l'agent")
}

#[tokio::test]
async fn developer_creates_staging_on_a_remote_server() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let project = git_project(&state, &dev, "web").await;
    let remote = add_server(&state, "noeud-1", Some("198.51.100.9")).await;
    let mut agent = state.agents.attach_channel(ServerId(remote));

    let r = send(
        &state,
        &dev,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(staging(remote, "develop")),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let body = r.json();
    let view = &body["environment"];
    assert_eq!(view["name"], "staging");
    assert_eq!(view["branch"], "develop");
    assert_eq!(view["server"]["id"], remote.to_string());
    assert_eq!(view["server"]["name"], "noeud-1");
    assert_eq!(view["server"]["online"], true);
    assert_eq!(view["server"]["draining"], false);
    assert_eq!(view["server"]["revoked"], false);
    assert_eq!(view["moving"], Value::Null);
    assert_eq!(view["status"], "none");
    assert_eq!(view["last_deployment_at"], Value::Null);
    assert_eq!(view["volumes_left_on"], json!([]));
    // Domaine genere avec l'IP du serveur choisi, servi par son proxy.
    assert_eq!(view["domains"], 1);
    assert_eq!(body["secrets_to_provide"], json!([]));
    let host = "staging.web.198.51.100.9.sslip.io";
    let generated: Vec<String> = sqlx::query_scalar(
        "SELECT host FROM domains WHERE environment_id = $1::uuid AND generated",
    )
    .bind(view["id"].as_str().unwrap())
    .fetch_all(&state.db)
    .await
    .unwrap();
    assert_eq!(generated, [host]);
    assert!(
        routed_hosts(&mut agent).await.contains(&host.to_string()),
        "route du domaine genere poussee au serveur de staging"
    );
    // Audit sans valeur.
    let audit = audits(&state, "environment.create").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["project_id"], project);
    assert_eq!(audit[0]["environment"], "staging");
    assert_eq!(audit[0]["server_id"], remote.to_string());
    assert_eq!(audit[0]["copied_secrets"], 0);

    // Liste : production (sans serveur : aucune base de test n'a de serveur
    // local) reste visible, elle compte dans le plafond.
    let list = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{project}/environments"),
        None,
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.raw);
    let list = list.json();
    let names: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["production", "staging"]);
    assert_eq!(list[0]["server"], Value::Null);
    assert_eq!(list[0]["branch"], Value::Null);
    assert_eq!(list[1], *view);

    // Le projet expose le serveur et la branche de chaque environnement.
    let p = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{project}"),
        None,
    )
    .await
    .json();
    assert_eq!(p["environments"][0]["server_id"], Value::Null);
    assert_eq!(p["environments"][1]["server_id"], remote.to_string());
    assert_eq!(p["environments"][1]["branch"], "develop");

    // Projet inconnu : 404.
    let missing = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{}/environments", Uuid::new_v4()),
        None,
    )
    .await;
    assert_eq!(missing.status, 404, "{}", missing.raw);
}

#[tokio::test]
async fn viewer_lists_but_cannot_create() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let viewer = login(&state, "viewer").await;
    let project = git_project(&state, &dev, "web").await;
    let remote = add_server(&state, "noeud-1", None).await;

    let list = send(
        &state,
        &viewer,
        "GET",
        &format!("/api/projects/{project}/environments"),
        None,
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.raw);
    let r = send(
        &state,
        &viewer,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(staging(remote, "develop")),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    let p = send(
        &state,
        &viewer,
        "PATCH",
        &format!("/api/projects/{project}/environments/production"),
        Some(json!({ "branch": "develop" })),
    )
    .await;
    assert_eq!(p.status, 403, "{}", p.raw);
    assert_eq!(environment_id(&state, &project, "staging").await, None);
}

#[tokio::test]
async fn developer_cannot_copy_secrets() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let project = git_project(&state, &dev, "web").await;
    let remote = add_server(&state, "noeud-1", None).await;
    let mut body = staging(remote, "develop");
    body["copy_secrets"] = json!(true);

    let r = send(
        &state,
        &dev,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(body),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "copy_secrets_forbidden");
    assert_eq!(environment_id(&state, &project, "staging").await, None);
    assert!(audits(&state, "environment.create").await.is_empty());
}

#[tokio::test]
async fn admin_copies_secrets_and_it_is_audited_without_values() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let project = git_project(&state, &admin, "web").await;
    let production = environment_id(&state, &project, "production")
        .await
        .unwrap();
    let value = random_value(48);
    add_secret(&state, production, "STRIPE_KEY", &value).await;
    let remote = add_server(&state, "noeud-1", None).await;

    // Sans la case : le secret est a fournir.
    let plain = send(
        &state,
        &admin,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(json!({ "name": "preview", "server_id": remote, "branch": "preview" })),
    )
    .await;
    assert_eq!(plain.status, 201, "{}", plain.raw);
    assert_eq!(plain.json()["secrets_to_provide"], json!(["STRIPE_KEY"]));

    let mut body = staging(remote, "develop");
    body["copy_secrets"] = json!(true);
    let r = send(
        &state,
        &admin,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(body),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.json()["secrets_to_provide"], json!([]));
    assert!(!r.raw.contains(&value), "aucune valeur renvoyee");
    let staging_id = environment_id(&state, &project, "staging").await.unwrap();
    let sealed: Vec<u8> = sqlx::query_scalar(
        "SELECT value_sealed FROM project_variables WHERE environment_id = $1 AND key = 'STRIPE_KEY'",
    )
    .bind(staging_id)
    .fetch_one(&state.db)
    .await
    .unwrap();
    let opened = Owner::Project {
        environment: staging_id,
        key: "STRIPE_KEY",
    }
    .open(&state.secrets, &sealed)
    .unwrap();
    assert_eq!(opened.as_slice(), value.as_bytes());

    let audit = audits(&state, "environment.create").await;
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0]["copied_secrets"], 0);
    assert_eq!(audit[1]["copied_secrets"], 1);
    let text = audit[1].to_string();
    assert!(!text.contains(&value), "valeur absente de l'audit");
    assert!(!text.contains("STRIPE_KEY"), "cle absente de l'audit");
}

#[tokio::test]
async fn duplicate_name_and_branch_are_refused() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let project = git_project(&state, &dev, "web").await;
    let remote = add_server(&state, "noeud-1", None).await;
    let path = format!("/api/projects/{project}/environments");
    let first = send(
        &state,
        &dev,
        "POST",
        &path,
        Some(staging(remote, "develop")),
    )
    .await;
    assert_eq!(first.status, 201, "{}", first.raw);

    let cases = [
        (staging(remote, "other"), 409, "name_taken"),
        (
            json!({ "name": "production", "server_id": remote, "branch": "x" }),
            409,
            "name_taken",
        ),
        (
            json!({ "name": "qa", "server_id": remote, "branch": "develop" }),
            409,
            "branch_in_use",
        ),
        (
            json!({ "name": "qa", "server_id": remote, "branch": "main" }),
            409,
            "branch_in_use",
        ),
        (
            json!({ "name": "Q A", "server_id": remote, "branch": "qa" }),
            422,
            "invalid_name",
        ),
        (
            json!({ "name": "qa", "server_id": remote, "branch": "a b" }),
            422,
            "invalid_branch",
        ),
        (
            json!({ "name": "qa", "server_id": remote }),
            422,
            "invalid_branch",
        ),
        (
            json!({ "name": "qa", "server_id": Uuid::new_v4(), "branch": "qa" }),
            422,
            "unknown_server",
        ),
        (
            json!({ "name": "qa", "server_id": "pas-un-uuid", "branch": "qa" }),
            422,
            "unknown_server",
        ),
        (
            json!({ "name": "qa", "server_id": remote, "branch": "qa", "copy_from": "absent" }),
            422,
            "unknown_copy_source",
        ),
    ];
    for (body, status, code) in cases {
        let r = send(&state, &dev, "POST", &path, Some(body.clone())).await;
        assert_eq!(r.status, status, "{body} : {}", r.raw);
        assert_eq!(r.code(), code, "{body}");
    }

    // Serveur en drainage, puis revoque.
    let draining = add_server(&state, "noeud-2", None).await;
    sqlx::query("UPDATE servers SET draining_at = now() WHERE id = $1")
        .bind(draining)
        .execute(&state.db)
        .await
        .unwrap();
    let r = send(
        &state,
        &dev,
        "POST",
        &path,
        Some(json!({ "name": "qa", "server_id": draining, "branch": "qa" })),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("server_draining")),
        "{}",
        r.raw
    );
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(draining)
        .execute(&state.db)
        .await
        .unwrap();
    let r = send(
        &state,
        &dev,
        "POST",
        &path,
        Some(json!({ "name": "qa", "server_id": draining, "branch": "qa" })),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("server_revoked")),
        "{}",
        r.raw
    );

    // Plafond : 10 environnements, production comprise.
    for i in 2..10 {
        let r = send(
            &state,
            &dev,
            "POST",
            &path,
            Some(json!({ "name": format!("env{i}"), "server_id": remote, "branch": format!("b{i}") })),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
    }
    let r = send(
        &state,
        &dev,
        "POST",
        &path,
        Some(json!({ "name": "env10", "server_id": remote, "branch": "b10" })),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("too_many_environments")),
        "{}",
        r.raw
    );
}

/// Copie des secrets : les plafonds du projet (1 Mio de secrets) sont
/// verifies dans la transaction de la creation ; un depassement est une
/// 422 et rien n'est cree.
#[tokio::test]
async fn copying_secrets_beyond_the_project_cap_is_refused() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let project = git_project(&state, &admin, "web").await;
    let production = environment_id(&state, &project, "production")
        .await
        .unwrap();
    // 20 secrets de 30 000 octets : 600 Ko, deux fois plus apres copie.
    for i in 0..20 {
        add_secret(
            &state,
            production,
            &format!("BIG_{i}"),
            &random_value(30_000),
        )
        .await;
    }
    let remote = add_server(&state, "noeud-1", None).await;
    let mut body = staging(remote, "develop");
    body["copy_secrets"] = json!(true);
    let r = send(
        &state,
        &admin,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(body),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(environment_id(&state, &project, "staging").await, None);
    assert!(audits(&state, "environment.create").await.is_empty());
}

#[tokio::test]
async fn project_created_on_a_chosen_server() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let remote = add_server(&state, "noeud-1", Some("198.51.100.9")).await;
    let draining = add_server(&state, "noeud-2", None).await;
    sqlx::query("UPDATE servers SET draining_at = now() WHERE id = $1")
        .bind(draining)
        .execute(&state.db)
        .await
        .unwrap();
    let new_project = |name: &str, server: Value| {
        json!({
            "name": name,
            "source": { "type": "image", "image": "nginx:1.27" },
            "server_id": server,
        })
    };

    let r = send(
        &state,
        &dev,
        "POST",
        "/api/projects",
        Some(new_project("vitrine", json!(remote))),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let p = r.json();
    assert_eq!(p["environments"][0]["name"], "production");
    assert_eq!(p["environments"][0]["server_id"], remote.to_string());
    assert_eq!(p["environments"][0]["branch"], Value::Null);
    let hosts: Vec<String> =
        sqlx::query_scalar("SELECT host FROM domains WHERE project_id = $1::uuid AND generated")
            .bind(p["id"].as_str().unwrap())
            .fetch_all(&state.db)
            .await
            .unwrap();
    assert_eq!(hosts, ["vitrine.198.51.100.9.sslip.io"]);

    let r = send(
        &state,
        &dev,
        "POST",
        "/api/projects",
        Some(new_project("autre", json!(draining))),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("server_draining")),
        "{}",
        r.raw
    );
    let r = send(
        &state,
        &dev,
        "POST",
        "/api/projects",
        Some(new_project("autre", json!(Uuid::new_v4()))),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (422, json!("unknown_server")),
        "{}",
        r.raw
    );
    let none: i64 = sqlx::query_scalar("SELECT count(*) FROM projects WHERE name = 'autre'")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(none, 0);
}

#[tokio::test]
async fn production_branch_is_changed_in_git_settings_only() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let project = git_project(&state, &dev, "web").await;
    let remote = add_server(&state, "noeud-1", None).await;
    let created = send(
        &state,
        &dev,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(staging(remote, "develop")),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.raw);

    let prod = send(
        &state,
        &dev,
        "PATCH",
        &format!("/api/projects/{project}/environments/production"),
        Some(json!({ "branch": "release" })),
    )
    .await;
    assert_eq!(
        (prod.status, prod.code()),
        (409, json!("production_branch_in_git_settings")),
        "{}",
        prod.raw
    );

    let path = format!("/api/projects/{project}/environments/staging");
    let taken = send(
        &state,
        &dev,
        "PATCH",
        &path,
        Some(json!({ "branch": "main" })),
    )
    .await;
    assert_eq!((taken.status, taken.code()), (409, json!("branch_in_use")));
    let bad = send(
        &state,
        &dev,
        "PATCH",
        &path,
        Some(json!({ "branch": "a b" })),
    )
    .await;
    assert_eq!((bad.status, bad.code()), (422, json!("invalid_branch")));
    let ok = send(
        &state,
        &dev,
        "PATCH",
        &path,
        Some(json!({ "branch": "next" })),
    )
    .await;
    assert_eq!(ok.status, 200, "{}", ok.raw);
    assert_eq!(ok.json()["branch"], "next");
    assert_eq!(ok.json()["name"], "staging");
    let audit = audits(&state, "environment.update").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["environment"], "staging");
    assert_eq!(audit[0]["branch"], "next");
    assert_eq!(audit[0]["previous_branch"], "develop");
    let unknown = send(
        &state,
        &dev,
        "PATCH",
        &format!("/api/projects/{project}/environments/absent"),
        Some(json!({ "branch": "x" })),
    )
    .await;
    assert_eq!(unknown.status, 404, "{}", unknown.raw);

    // Branche de production (reglages Git du projet) : jamais celle d'un
    // autre environnement (D4).
    let p = send(
        &state,
        &dev,
        "PATCH",
        &format!("/api/projects/{project}"),
        Some(json!({ "branch": "next" })),
    )
    .await;
    assert_eq!(
        (p.status, p.code()),
        (409, json!("branch_in_use")),
        "{}",
        p.raw
    );
    let g = send(
        &state,
        &dev,
        "PATCH",
        &format!("/api/projects/{project}/git"),
        Some(json!({ "branch": "next" })),
    )
    .await;
    assert_eq!(
        (g.status, g.code()),
        (409, json!("branch_in_use")),
        "{}",
        g.raw
    );
    let p = send(
        &state,
        &dev,
        "PATCH",
        &format!("/api/projects/{project}"),
        Some(json!({ "branch": "release" })),
    )
    .await;
    assert_eq!(p.status, 200, "{}", p.raw);
}

/// Controle d'acces objet : un environnement n'est atteint que par son
/// projet.
#[tokio::test]
async fn environment_of_another_project_is_not_reachable() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let a = git_project(&state, &dev, "alpha").await;
    let b = git_project(&state, &dev, "beta").await;
    let remote = add_server(&state, "noeud-1", None).await;
    let r = send(
        &state,
        &dev,
        "POST",
        &format!("/api/projects/{b}/environments"),
        Some(json!({ "name": "secret-env", "server_id": remote, "branch": "develop" })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let b_env = r.json()["environment"]["id"].as_str().unwrap().to_string();

    // Nom d'un environnement de B sous A : 404, rien ne change.
    let patch = send(
        &state,
        &dev,
        "PATCH",
        &format!("/api/projects/{a}/environments/secret-env"),
        Some(json!({ "branch": "hijack" })),
    )
    .await;
    assert_eq!(patch.status, 404, "{}", patch.raw);
    let branch: Option<String> =
        sqlx::query_scalar("SELECT branch FROM environments WHERE id = $1::uuid")
            .bind(&b_env)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(branch.as_deref(), Some("develop"));
    // Copie depuis un environnement de B (par nom ou identifiant) : refusee.
    for source in ["secret-env", b_env.as_str()] {
        let copy = send(
            &state,
            &dev,
            "POST",
            &format!("/api/projects/{a}/environments"),
            Some(json!({ "name": "qa", "server_id": remote, "branch": "qa", "copy_from": source })),
        )
        .await;
        assert_eq!(
            (copy.status, copy.code()),
            (422, json!("unknown_copy_source")),
            "{}",
            copy.raw
        );
    }
    // La liste de A ne montre que ses environnements.
    let list = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{a}/environments"),
        None,
    )
    .await
    .json();
    let names: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["production"]);
    // Identifiant de projet invalide : 404.
    let bad = send(
        &state,
        &dev,
        "GET",
        "/api/projects/pas-un-uuid/environments",
        None,
    )
    .await;
    assert_eq!(bad.status, 404, "{}", bad.raw);
}

/// Les lectures n'ecrivent jamais le placement (regle du tour 2 de P04) :
/// un environnement sans serveur est montre sur le serveur local ou il
/// sera place, par la liste des environnements comme par le projet, et la
/// colonne reste vide jusqu'au premier deploiement.
#[tokio::test]
async fn reading_environments_does_not_place_them() {
    let (state, _pg) = common::state().await;
    let viewer = login(&state, "viewer").await;
    let dev = login(&state, "developer").await;
    // Aucun serveur : production creee sans serveur.
    let project = git_project(&state, &dev, "web").await;
    let local = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, 'local', 'local', 'control', $1::text)",
    )
    .bind(local)
    .execute(&state.db)
    .await
    .unwrap();

    let list = send(
        &state,
        &viewer,
        "GET",
        &format!("/api/projects/{project}/environments"),
        None,
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.raw);
    assert_eq!(list.json()[0]["server"]["id"], local.to_string());
    let p = send(
        &state,
        &viewer,
        "GET",
        &format!("/api/projects/{project}"),
        None,
    )
    .await;
    assert_eq!(p.status, 200, "{}", p.raw);
    assert_eq!(p.json()["environments"][0]["server_id"], local.to_string());
    // Apercu, services, deploiements et domaines de l'environnement :
    // lectures, elles non plus n'ecrivent rien.
    for path in [
        format!("/api/projects/{project}/overview?env=production"),
        format!("/api/projects/{project}/services?env=production"),
        format!("/api/deployments?project={project}&environment=production"),
        format!("/api/domains?project={project}&environment=production"),
    ] {
        let r = send(&state, &viewer, "GET", &path, None).await;
        assert_eq!(r.status, 200, "{path} : {}", r.raw);
    }
    let stored: Option<Uuid> = sqlx::query_scalar(
        "SELECT server_id FROM environments WHERE project_id = $1::uuid AND name = 'production'",
    )
    .bind(&project)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(stored, None, "une lecture n'ecrit pas le placement");
}

/// L'audit d'un changement de branche porte la branche lue sous le verrou
/// du projet, pas celle d'avant un changement concurrent.
#[tokio::test]
async fn audit_keeps_the_branch_seen_under_the_lock() {
    use control_plane::domain::environments as envs;
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let project = git_project(&state, &dev, "web").await;
    let remote = add_server(&state, "noeud-1", None).await;
    let r = send(
        &state,
        &dev,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(staging(remote, "develop")),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let staging_id = environment_id(&state, &project, "staging").await.unwrap();

    // Un autre changement de branche est en cours (non valide).
    let mut other = state.db.begin().await.unwrap();
    envs::set_branch(&mut other, staging_id, "concurrent")
        .await
        .unwrap();
    let path = format!("/api/projects/{project}/environments/staging");
    let (patched, ()) = tokio::join!(
        send(
            &state,
            &dev,
            "PATCH",
            &path,
            Some(json!({ "branch": "next" }))
        ),
        async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            other.commit().await.unwrap();
        }
    );
    assert_eq!(patched.status, 200, "{}", patched.raw);
    let audit = audits(&state, "environment.update").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["previous_branch"], "concurrent");
    assert_eq!(audit[0]["branch"], "next");
}

/// Debut d'un deplacement : meme format que les autres dates de l'API
/// (millisecondes, `Z`), pas les microsecondes de jiff (m5 de P06).
#[tokio::test]
async fn move_start_is_in_milliseconds_like_other_dates() {
    let (state, _pg) = common::state().await;
    let viewer = login(&state, "viewer").await;
    let dev = login(&state, "developer").await;
    let project = git_project(&state, &dev, "web").await;
    let old = add_server(&state, "ancien", Some("198.51.100.20")).await;
    let new = add_server(&state, "nouveau", Some("198.51.100.21")).await;
    let r = send(
        &state,
        &dev,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(staging(new, "develop")),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    sqlx::query(
        "UPDATE environments SET moving_from = $2,          move_started_at = '2026-12-10 08:09:10.123456+00'          WHERE project_id = $1::uuid AND name = 'staging'",
    )
    .bind(&project)
    .bind(old)
    .execute(&state.db)
    .await
    .unwrap();
    let list = send(
        &state,
        &viewer,
        "GET",
        &format!("/api/projects/{project}/environments"),
        None,
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.raw);
    let staging = list
        .json()
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "staging")
        .cloned()
        .unwrap();
    assert_eq!(
        staging["moving"]["started_at"], "2026-12-10T08:09:10.123Z",
        "{staging}"
    );
}
