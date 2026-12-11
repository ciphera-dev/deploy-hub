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
async fn project_list_names_every_environment() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let web = git_project(&state, &dev, "web").await;
    let api = git_project(&state, &dev, "api").await;
    let remote = add_server(&state, "noeud-1", None).await;
    for (name, branch) in [("staging", "develop"), ("qa", "release")] {
        let r = send(
            &state,
            &dev,
            "POST",
            &format!("/api/projects/{web}/environments"),
            Some(json!({ "name": name, "server_id": remote, "branch": branch })),
        )
        .await;
        assert_eq!(r.status, 201, "{}", r.raw);
    }

    let r = send(&state, &dev, "GET", "/api/projects", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let list = r.json();
    let of = |id: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .cloned()
            .unwrap()
    };
    // Tous les environnements, production en tete (ordre de creation) ;
    // `environment` garde son sens (le premier, production).
    assert_eq!(
        of(&web)["environments"],
        json!(["production", "staging", "qa"])
    );
    assert_eq!(of(&web)["environment"], "production");
    assert_eq!(of(&api)["environments"], json!(["production"]));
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

// --- Deplacement, suppression, revocation protegee, IP (tache 8) ----------

/// Ordres de build ou de deploiement recus (identifiants des deploiements).
fn launches(orders: &[ControlToAgent]) -> Vec<Uuid> {
    let mut out = Vec::new();
    for o in orders {
        let id = match o {
            ControlToAgent::Build(spec) => spec.deployment_id.0,
            ControlToAgent::Deploy(spec) => spec.deployment_id.0,
            _ => continue,
        };
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Ordres en attente sur la file d'un agent simule (hors `RequestState`).
fn drain(rx: &mut tokio::sync::mpsc::Receiver<ControlToAgent>) -> Vec<ControlToAgent> {
    let mut out = Vec::new();
    while let Ok(m) = rx.try_recv() {
        if !matches!(m, ControlToAgent::RequestState) {
            out.push(m);
        }
    }
    out
}

/// `RemoveEnvironment` recus : (environnement, purge, deploiements listes).
fn env_removals(orders: &[ControlToAgent]) -> Vec<(Uuid, bool, Vec<Uuid>)> {
    orders
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::RemoveEnvironment {
                environment_id,
                purge_volumes,
                deployments,
                ..
            } => Some((
                environment_id.0,
                *purge_volumes,
                deployments.iter().map(|d| d.0).collect(),
            )),
            _ => None,
        })
        .collect()
}

fn removed_certificates(orders: &[ControlToAgent]) -> Vec<String> {
    orders
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::RemoveCertificate { host } => Some(host.clone()),
            _ => None,
        })
        .collect()
}

fn removed_deployments(orders: &[ControlToAgent]) -> Vec<Uuid> {
    orders
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::RemoveDeployment { deployment_id } => Some(deployment_id.0),
            _ => None,
        })
        .collect()
}

/// Execute les taches en file, comme le travailleur (deploiements et
/// nettoyages ; les autres sont closes sans effet).
async fn run_jobs(state: &AppState) {
    use control_plane::domain::deployments::{orchestrator, retention};
    use control_plane::jobs::{self, JobKind};
    for _ in 0..100 {
        let Some(job) = jobs::claim(&state.db, &state.clock, "test").await.unwrap() else {
            return;
        };
        let id = job.id;
        let result = match job.kind {
            JobKind::Deploy => orchestrator::handle_deploy(state, job).await,
            JobKind::Cleanup => retention::handle_cleanup(state, job).await,
            _ => Ok(()),
        };
        let closed = match result {
            Ok(()) => jobs::complete(&state.db, &state.clock, id, "test")
                .await
                .unwrap(),
            Err(e) => jobs::fail(
                &state.db,
                &state.clock,
                id,
                "test",
                &e.message,
                jobs::Failure::Terminal,
            )
            .await
            .unwrap(),
        };
        assert!(closed, "tache {id:?} non close");
    }
    panic!("file de taches sans fin");
}

/// Message de l'agent `server` traite par le plan de controle.
async fn agent_says(state: &AppState, server: Uuid, msg: proto::AgentToControl) {
    control_plane::domain::deployments::orchestrator::on_agent_message(
        state,
        ServerId(server),
        msg,
    )
    .await;
}

fn environment_removed(environment: Uuid) -> proto::AgentToControl {
    proto::AgentToControl::EnvironmentRemoved {
        environment_id: shared::ids::EnvironmentId(environment),
    }
}

/// Deploiement `id` conclu avec succes par l'agent `server`.
async fn succeed(state: &AppState, server: Uuid, id: Uuid) {
    use proto::{AgentToControl, Stage, StageStatus};
    for stage in [
        Stage::Image,
        Stage::Start,
        Stage::Healthcheck,
        Stage::Switch,
    ] {
        for status in [StageStatus::Started, StageStatus::Succeeded] {
            agent_says(
                state,
                server,
                AgentToControl::DeployProgress {
                    deployment_id: shared::ids::DeploymentId(id),
                    stage,
                    status,
                },
            )
            .await;
        }
    }
    let status: String = sqlx::query_scalar("SELECT status FROM deployments WHERE id = $1")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(status, "success");
}

/// Deploiement termine deja passe sur `server` (ordres partis), insere
/// directement : ce que l'environnement y a laisse.
async fn past_deployment(state: &AppState, environment: Uuid, server: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO deployments (id, project_id, environment_id, trigger, server_id, status, \
         created_at, started_at, finished_at, deploy_sent_at) \
         SELECT $1, project_id, id, 'manual', $2, 'success', now() - interval '1 hour', \
                now() - interval '1 hour', now() - interval '1 hour', now() - interval '1 hour' \
         FROM environments WHERE id = $3",
    )
    .bind(id)
    .bind(server)
    .bind(environment)
    .execute(&state.db)
    .await
    .unwrap();
    id
}

/// Projet image `name` (service sur le port 8080) cree par l'API, sa
/// production placee sur `server` ; renvoie son identifiant.
async fn image_project(
    state: &AppState,
    session: &(String, String),
    name: &str,
    server: Uuid,
) -> String {
    let r = send(
        state,
        session,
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
    r.json()["id"].as_str().unwrap().to_string()
}

/// Environnement `name` d'un projet image, cree par l'API sur `server`.
async fn image_environment(
    state: &AppState,
    session: &(String, String),
    project: &str,
    name: &str,
    server: Uuid,
) -> Uuid {
    let r = send(
        state,
        session,
        "POST",
        &format!("/api/projects/{project}/environments"),
        Some(json!({ "name": name, "server_id": server })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    Uuid::parse_str(r.json()["environment"]["id"].as_str().unwrap()).unwrap()
}

/// Vue de l'environnement `name` dans la liste du projet.
async fn view_of(state: &AppState, session: &(String, String), project: &str, name: &str) -> Value {
    let r = send(
        state,
        session,
        "GET",
        &format!("/api/projects/{project}/environments"),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    r.json()
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("environnement {name} absent"))
}

/// Hotes de la table des routes de `server`.
async fn route_hosts(state: &AppState, server: Uuid) -> Vec<String> {
    let mut conn = state.db.acquire().await.unwrap();
    control_plane::domain::domains::route_table(&mut conn, &state.cfg, server)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.host)
        .collect()
}

async fn hosts_of(state: &AppState, environment: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT host FROM domains WHERE environment_id = $1 ORDER BY host")
        .bind(environment)
        .fetch_all(&state.db)
        .await
        .unwrap()
}

async fn placement(state: &AppState, environment: Uuid) -> (Option<Uuid>, Option<Uuid>) {
    sqlx::query_as("SELECT server_id, moving_from FROM environments WHERE id = $1")
        .bind(environment)
        .fetch_one(&state.db)
        .await
        .unwrap()
}

/// Retraits d'environnement en attente : (serveur, purge, raison).
async fn pending_removals(state: &AppState, environment: Uuid) -> Vec<(Uuid, bool, String)> {
    sqlx::query_as(
        "SELECT server_id, purge_volumes, reason FROM environment_removals \
         WHERE environment_id = $1 ORDER BY server_id",
    )
    .bind(environment)
    .fetch_all(&state.db)
    .await
    .unwrap()
}

async fn leftover_rows(state: &AppState, environment: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM environment_leftovers WHERE environment_id = $1")
        .bind(environment)
        .fetch_one(&state.db)
        .await
        .unwrap()
}

/// Corps confirme par le mot de passe (step-up).
fn confirmed(mut body: Value) -> Value {
    body["password"] = json!(PASSWORD.as_str());
    body
}

/// Deux serveurs distants connectes (A : 198.51.100.9, B : 203.0.113.20),
/// un projet image `web` dont la production et `staging` sont sur A.
struct Placement {
    state: AppState,
    _pg: common::TestDb,
    admin: (String, String),
    project: String,
    staging: Uuid,
    a: Uuid,
    b: Uuid,
    rx_a: tokio::sync::mpsc::Receiver<ControlToAgent>,
    rx_b: tokio::sync::mpsc::Receiver<ControlToAgent>,
}

async fn placement_setup() -> Placement {
    let (state, pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let a = add_server(&state, "noeud-a", Some("198.51.100.9")).await;
    let b = add_server(&state, "noeud-b", Some("203.0.113.20")).await;
    let rx_a = state.agents.attach_channel(ServerId(a));
    let rx_b = state.agents.attach_channel(ServerId(b));
    let project = image_project(&state, &admin, "web", a).await;
    let staging = image_environment(&state, &admin, &project, "staging", a).await;
    Placement {
        state,
        _pg: pg,
        admin,
        project,
        staging,
        a,
        b,
        rx_a,
        rx_b,
    }
}

impl Placement {
    fn path(&self, suffix: &str) -> String {
        format!(
            "/api/projects/{}/environments/staging{suffix}",
            self.project
        )
    }

    async fn start_move(&self, to: Uuid) -> common::api::Reply {
        send(
            &self.state,
            &self.admin,
            "POST",
            &self.path("/move"),
            Some(confirmed(json!({ "server_id": to }))),
        )
        .await
    }

    async fn finish(&self, purge_volumes: bool) -> common::api::Reply {
        send(
            &self.state,
            &self.admin,
            "POST",
            &self.path("/move/finish"),
            Some(confirmed(json!({ "purge_volumes": purge_volumes }))),
        )
        .await
    }

    async fn cancel(&self) -> common::api::Reply {
        send(
            &self.state,
            &self.admin,
            "DELETE",
            &self.path("/move"),
            Some(confirmed(json!({}))),
        )
        .await
    }

    /// Deplacement vers B demarre, deploiement construit et reussi sur B.
    async fn moved_and_ready(&mut self) -> Uuid {
        let r = self.start_move(self.b).await;
        assert_eq!(r.status, 202, "{}", r.raw);
        run_jobs(&self.state).await;
        let launched = launches(&drain(&mut self.rx_b));
        assert_eq!(launched.len(), 1, "{launched:?}");
        succeed(&self.state, self.b, launched[0]).await;
        launched[0]
    }
}

#[tokio::test]
async fn move_builds_on_the_new_server_and_old_keeps_serving() {
    let mut p = placement_setup().await;
    let old_host = "staging.web.198.51.100.9.sslip.io".to_string();
    assert_eq!(
        hosts_of(&p.state, p.staging).await,
        std::slice::from_ref(&old_host)
    );
    drain(&mut p.rx_a);
    drain(&mut p.rx_b);

    let r = p.start_move(p.b).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let view = r.json();
    assert_eq!(view["name"], "staging");
    assert_eq!(view["server"]["id"], p.b.to_string());
    assert_eq!(view["moving"]["from"]["id"], p.a.to_string());
    assert_eq!(view["moving"]["ready_to_finish"], false);
    assert_eq!(placement(&p.state, p.staging).await, (Some(p.b), Some(p.a)));
    // Un deploiement manuel mis en file pour le nouveau serveur, audite.
    let (trigger, status): (String, String) =
        sqlx::query_as("SELECT trigger, status FROM deployments WHERE environment_id = $1")
            .bind(p.staging)
            .fetch_one(&p.state.db)
            .await
            .unwrap();
    assert_eq!((trigger.as_str(), status.as_str()), ("manual", "queued"));
    let audit = audits(&p.state, "environment.move.start").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["from"], p.a.to_string());
    assert_eq!(audit[0]["to"], p.b.to_string());
    // Le domaine genere de l'ancien serveur reste pendant le deplacement
    // (reste m3 de P04).
    assert_eq!(
        hosts_of(&p.state, p.staging).await,
        std::slice::from_ref(&old_host)
    );

    run_jobs(&p.state).await;
    let launched = launches(&drain(&mut p.rx_b));
    assert_eq!(launched.len(), 1, "construit sur le nouveau serveur");
    assert!(
        launches(&drain(&mut p.rx_a)).is_empty(),
        "rien ne part a l'ancien serveur"
    );
    // L'ancien sert, le nouveau pas encore.
    assert!(route_hosts(&p.state, p.a).await.contains(&old_host));
    assert!(!route_hosts(&p.state, p.b).await.contains(&old_host));

    succeed(&p.state, p.b, launched[0]).await;
    assert!(route_hosts(&p.state, p.a).await.contains(&old_host));
    assert!(route_hosts(&p.state, p.b).await.contains(&old_host));
    let view = view_of(&p.state, &p.admin, &p.project, "staging").await;
    assert_eq!(view["moving"]["ready_to_finish"], true, "{view}");
}

#[tokio::test]
async fn finish_is_refused_before_a_success() {
    let mut p = placement_setup().await;
    // Rien a terminer.
    let r = p.finish(false).await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("not_moving")),
        "{}",
        r.raw
    );
    let r = p.start_move(p.b).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let r = p.finish(false).await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("move_not_ready")),
        "{}",
        r.raw
    );
    run_jobs(&p.state).await;
    let launched = launches(&drain(&mut p.rx_b));
    // Construit mais pas encore reussi : toujours pas pret.
    let r = p.finish(false).await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("move_not_ready")),
        "{}",
        r.raw
    );
    assert_eq!(placement(&p.state, p.staging).await, (Some(p.b), Some(p.a)));
    assert!(pending_removals(&p.state, p.staging).await.is_empty());
    succeed(&p.state, p.b, launched[0]).await;
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
}

#[tokio::test]
async fn finish_sends_remove_environment_and_certificates_to_the_old_server() {
    let mut p = placement_setup().await;
    let old = past_deployment(&p.state, p.staging, p.a).await;
    // Volumes deja purges sur A lors d'un passage precedent : la ligne
    // revient a « non purges » quand l'environnement quitte A de nouveau
    // (precision P01).
    sqlx::query(
        "INSERT INTO environment_leftovers (environment_id, project_id, environment_name, \
         server_id, reason, left_at, purged_at) \
         VALUES ($1, $2::uuid, 'staging', $3, 'moved', now() - interval '2 days', \
                 now() - interval '1 day')",
    )
    .bind(p.staging)
    .bind(&p.project)
    .bind(p.a)
    .execute(&p.state.db)
    .await
    .unwrap();
    let moved = p.moved_and_ready().await;
    drain(&mut p.rx_a);
    drain(&mut p.rx_b);

    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(placement(&p.state, p.staging).await, (Some(p.b), None));
    // Domaine genere recree avec l'IP du nouveau serveur.
    let new_host = "staging.web.203.0.113.20.sslip.io".to_string();
    let old_host = "staging.web.198.51.100.9.sslip.io".to_string();
    assert_eq!(
        hosts_of(&p.state, p.staging).await,
        std::slice::from_ref(&new_host)
    );
    let to_a = drain(&mut p.rx_a);
    assert_eq!(
        env_removals(&to_a),
        vec![(p.staging, false, vec![old])],
        "seuls les deploiements faits sur l'ancien serveur"
    );
    assert!(removed_certificates(&to_a).contains(&old_host), "{to_a:?}");
    assert!(launches(&to_a).is_empty());
    let to_b = drain(&mut p.rx_b);
    assert!(env_removals(&to_b).is_empty());
    assert!(!removed_deployments(&to_b).contains(&moved));
    assert!(!route_hosts(&p.state, p.a).await.contains(&old_host));
    assert!(route_hosts(&p.state, p.b).await.contains(&new_host));
    assert_eq!(
        pending_removals(&p.state, p.staging).await,
        vec![(p.a, false, "moved".to_string())]
    );
    // Volumes gardes sur A (D6), signales.
    let view = view_of(&p.state, &p.admin, &p.project, "staging").await;
    assert_eq!(view["volumes_left_on"], json!(["noeud-a"]), "{view}");
    assert_eq!(view["moving"], Value::Null);
    let audit = audits(&p.state, "environment.move.finish").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["from"], p.a.to_string());
    assert_eq!(audit[0]["purge_volumes"], false);

    // Accuse de A : retrait fait, deploiements de A nettoyes.
    agent_says(&p.state, p.a, environment_removed(p.staging)).await;
    assert!(pending_removals(&p.state, p.staging).await.is_empty());
    let cleaned: bool =
        sqlx::query_scalar("SELECT cleaned_at IS NOT NULL FROM deployments WHERE id = $1")
            .bind(old)
            .fetch_one(&p.state.db)
            .await
            .unwrap();
    assert!(cleaned);
    // Volumes toujours la : la ligne reste.
    let view = view_of(&p.state, &p.admin, &p.project, "staging").await;
    assert_eq!(view["volumes_left_on"], json!(["noeud-a"]));
}

#[tokio::test]
async fn finish_on_a_v7_old_server_falls_back_and_reports_volumes_left() {
    let mut p = placement_setup().await;
    let old = past_deployment(&p.state, p.staging, p.a).await;
    p.moved_and_ready().await;
    // L'ancien serveur parle la v7 : pas de `RemoveEnvironment`.
    p.rx_a = p.state.agents.attach_channel_as(ServerId(p.a), 7, None);

    let r = p.finish(true).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let to_a = drain(&mut p.rx_a);
    assert!(env_removals(&to_a).is_empty(), "{to_a:?}");
    assert_eq!(removed_deployments(&to_a), vec![old]);
    // Repli fait : plus de retrait en attente, volumes restes signales
    // malgre la purge demandee.
    assert!(pending_removals(&p.state, p.staging).await.is_empty());
    let view = view_of(&p.state, &p.admin, &p.project, "staging").await;
    assert_eq!(view["volumes_left_on"], json!(["noeud-a"]), "{view}");
}

#[tokio::test]
async fn removal_is_resent_on_reconnect_until_acknowledged() {
    let mut p = placement_setup().await;
    p.moved_and_ready().await;
    // L'ancien serveur est absent a la fin du deplacement.
    p.state.agents.disconnect(ServerId(p.a));
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(pending_removals(&p.state, p.staging).await.len(), 1);

    let mut rx = p.state.agents.attach_channel(ServerId(p.a));
    agent_says(
        &p.state,
        p.a,
        proto::AgentToControl::State(Default::default()),
    )
    .await;
    let orders = drain(&mut rx);
    assert_eq!(env_removals(&orders).len(), 1, "{orders:?}");
    // Etat redemande sans accuse : renvoye.
    agent_says(
        &p.state,
        p.a,
        proto::AgentToControl::State(Default::default()),
    )
    .await;
    assert_eq!(env_removals(&drain(&mut rx)).len(), 1);
    // Accuse d'un autre serveur : ignore.
    agent_says(&p.state, p.b, environment_removed(p.staging)).await;
    assert_eq!(pending_removals(&p.state, p.staging).await.len(), 1);
    agent_says(&p.state, p.a, environment_removed(p.staging)).await;
    assert!(pending_removals(&p.state, p.staging).await.is_empty());
    agent_says(
        &p.state,
        p.a,
        proto::AgentToControl::State(Default::default()),
    )
    .await;
    assert!(env_removals(&drain(&mut rx)).is_empty());
}

#[tokio::test]
async fn cancel_returns_to_the_old_server() {
    let mut p = placement_setup().await;
    let old_host = "staging.web.198.51.100.9.sslip.io".to_string();
    let r = p.start_move(p.b).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    run_jobs(&p.state).await;
    let launched = launches(&drain(&mut p.rx_b));
    // Deploiement en cours sur le nouveau serveur : annulation refusee.
    let r = p.cancel().await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("deployment_in_progress")),
        "{}",
        r.raw
    );
    succeed(&p.state, p.b, launched[0]).await;
    drain(&mut p.rx_a);
    drain(&mut p.rx_b);

    let r = p.cancel().await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(placement(&p.state, p.staging).await, (Some(p.a), None));
    // Le nouveau serveur est vide de cet environnement.
    let to_b = drain(&mut p.rx_b);
    assert_eq!(
        env_removals(&to_b),
        vec![(p.staging, false, vec![launched[0]])]
    );
    assert!(removed_certificates(&to_b).contains(&old_host));
    assert!(env_removals(&drain(&mut p.rx_a)).is_empty());
    assert!(route_hosts(&p.state, p.a).await.contains(&old_host));
    assert!(!route_hosts(&p.state, p.b).await.contains(&old_host));
    assert_eq!(hosts_of(&p.state, p.staging).await, [old_host]);
    assert_eq!(audits(&p.state, "environment.move.cancel").await.len(), 1);
    let r = p.cancel().await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("not_moving")),
        "{}",
        r.raw
    );
}

#[tokio::test]
async fn move_back_is_refused_while_removal_pends() {
    let mut p = placement_setup().await;
    past_deployment(&p.state, p.staging, p.a).await;
    p.moved_and_ready().await;
    p.state.agents.disconnect(ServerId(p.a));
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    p.rx_a = p.state.agents.attach_channel(ServerId(p.a));
    let r = p.start_move(p.a).await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("removal_pending")),
        "{}",
        r.raw
    );
    assert_eq!(placement(&p.state, p.staging).await, (Some(p.b), None));
    assert_eq!(leftover_rows(&p.state, p.staging).await, 1);
    agent_says(&p.state, p.a, environment_removed(p.staging)).await;
    let r = p.start_move(p.a).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    // Ses volumes laisses sur A redeviennent les siens.
    let view = r.json();
    assert_eq!(view["volumes_left_on"], json!([]), "{view}");
}

/// Refus controles avant la confirmation renforcee ; un mauvais mot de
/// passe est refuse et audite.
#[tokio::test]
async fn move_refusals_are_explained() {
    let mut p = placement_setup().await;
    let offline = add_server(&p.state, "noeud-c", Some("203.0.113.30")).await;
    let draining = add_server(&p.state, "noeud-d", Some("203.0.113.31")).await;
    let _rx_d = p.state.agents.attach_channel(ServerId(draining));
    sqlx::query("UPDATE servers SET draining_at = now() WHERE id = $1")
        .bind(draining)
        .execute(&p.state.db)
        .await
        .unwrap();
    for (to, status, code) in [
        (p.a, 409, "same_server"),
        (offline, 409, "server_offline"),
        (draining, 409, "server_draining"),
        (Uuid::new_v4(), 422, "unknown_server"),
    ] {
        let r = p.start_move(to).await;
        assert_eq!((r.status, r.code()), (status, json!(code)), "{}", r.raw);
    }
    // Deploiement en file : refuse.
    let dev = login(&p.state, "developer").await;
    let r = send(
        &p.state,
        &dev,
        "POST",
        &format!("/api/projects/{}/deployments", p.project),
        Some(json!({ "environment": "staging" })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let r = p.start_move(p.b).await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("deployment_in_progress")),
        "{}",
        r.raw
    );
    run_jobs(&p.state).await;
    let launched = launches(&drain(&mut p.rx_a));
    succeed(&p.state, p.a, launched[0]).await;
    // Mauvais mot de passe : 401, audite, rien ne bouge.
    let r = send(
        &p.state,
        &p.admin,
        "POST",
        &p.path("/move"),
        Some(json!({ "server_id": p.b, "password": "mauvais" })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(audits(&p.state, "environment.move.failure").await.len(), 1);
    assert_eq!(placement(&p.state, p.staging).await, (Some(p.a), None));
    // Sans mot de passe : 422.
    let r = send(
        &p.state,
        &p.admin,
        "POST",
        &p.path("/move"),
        Some(json!({ "server_id": p.b })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    let r = p.start_move(p.b).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let r = p.start_move(p.b).await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("move_in_progress")),
        "{}",
        r.raw
    );
}

#[tokio::test]
async fn developer_cannot_move_or_delete() {
    let p = placement_setup().await;
    let dev = login(&p.state, "developer").await;
    for (method, suffix, body) in [
        ("POST", "/move", json!({ "server_id": p.b })),
        ("POST", "/move/finish", json!({ "purge_volumes": false })),
        ("DELETE", "/move", json!({})),
        ("DELETE", "", json!({ "purge_volumes": true })),
    ] {
        let r = send(
            &p.state,
            &dev,
            method,
            &p.path(suffix),
            Some(confirmed(body)),
        )
        .await;
        assert_eq!(r.status, 403, "{method} {suffix} : {}", r.raw);
    }
    assert_eq!(placement(&p.state, p.staging).await, (Some(p.a), None));
    let done: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action LIKE 'environment.move%' \
         OR action = 'environment.delete'",
    )
    .fetch_one(&p.state.db)
    .await
    .unwrap();
    assert_eq!(done, 0);
}

/// Production ne se supprime pas ; un environnement n'est atteint que par
/// son projet (controle d'acces objet).
#[tokio::test]
async fn production_cannot_be_deleted() {
    let p = placement_setup().await;
    let r = send(
        &p.state,
        &p.admin,
        "DELETE",
        &format!("/api/projects/{}/environments/production", p.project),
        Some(confirmed(json!({ "purge_volumes": false }))),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("production_environment")),
        "{}",
        r.raw
    );
    // `staging` du projet `web` vise sous un autre projet : 404, rien ne
    // change.
    let other = image_project(&p.state, &p.admin, "autre", p.a).await;
    for (method, suffix, body) in [
        ("DELETE", "", json!({ "purge_volumes": false })),
        ("POST", "/move", json!({ "server_id": p.b })),
        ("POST", "/move/finish", json!({ "purge_volumes": false })),
        ("DELETE", "/move", json!({})),
    ] {
        let r = send(
            &p.state,
            &p.admin,
            method,
            &format!("/api/projects/{other}/environments/staging{suffix}"),
            Some(confirmed(body)),
        )
        .await;
        assert_eq!(r.status, 404, "{method} {suffix} : {}", r.raw);
    }
    assert_eq!(placement(&p.state, p.staging).await, (Some(p.a), None));
    assert_eq!(
        environment_id(&p.state, &p.project, "staging").await,
        Some(p.staging)
    );
}

#[tokio::test]
async fn delete_removes_everywhere_it_ran() {
    let mut p = placement_setup().await;
    let on_a = past_deployment(&p.state, p.staging, p.a).await;
    let on_b = past_deployment(&p.state, p.staging, p.b).await;
    let host = "staging.web.198.51.100.9.sslip.io".to_string();
    drain(&mut p.rx_a);
    drain(&mut p.rx_b);
    let r = send(
        &p.state,
        &p.admin,
        "DELETE",
        &p.path(""),
        Some(confirmed(json!({ "purge_volumes": true }))),
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(environment_id(&p.state, &p.project, "staging").await, None);
    let to_a = drain(&mut p.rx_a);
    let to_b = drain(&mut p.rx_b);
    assert_eq!(env_removals(&to_a), vec![(p.staging, true, vec![on_a])]);
    assert_eq!(env_removals(&to_b), vec![(p.staging, true, vec![on_b])]);
    assert!(removed_certificates(&to_a).contains(&host));
    assert!(removed_certificates(&to_b).contains(&host));
    assert!(!route_hosts(&p.state, p.a).await.contains(&host));
    let mut pending = pending_removals(&p.state, p.staging).await;
    pending.sort();
    let mut expected = vec![
        (p.a, true, "deleted".to_string()),
        (p.b, true, "deleted".to_string()),
    ];
    expected.sort();
    assert_eq!(pending, expected);
    let audit = audits(&p.state, "environment.delete").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["environment"], "staging");
    assert_eq!(audit[0]["purge_volumes"], true);
    // Accuse : la ligne de ce serveur disparait, environnement supprime.
    agent_says(&p.state, p.a, environment_removed(p.staging)).await;
    assert_eq!(pending_removals(&p.state, p.staging).await.len(), 1);
    // Supprimer de nouveau : 404.
    let r = send(
        &p.state,
        &p.admin,
        "DELETE",
        &p.path(""),
        Some(confirmed(json!({ "purge_volumes": true }))),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
}

#[tokio::test]
async fn delete_is_refused_while_a_deployment_runs() {
    let p = placement_setup().await;
    let dev = login(&p.state, "developer").await;
    let r = send(
        &p.state,
        &dev,
        "POST",
        &format!("/api/projects/{}/deployments", p.project),
        Some(json!({ "environment": "staging" })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let r = send(
        &p.state,
        &p.admin,
        "DELETE",
        &p.path(""),
        Some(confirmed(json!({ "purge_volumes": false }))),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("deployment_in_progress")),
        "{}",
        r.raw
    );
    assert_eq!(
        environment_id(&p.state, &p.project, "staging").await,
        Some(p.staging)
    );
}

/// Decision (precision P01) : a la suppression d'un projet, les retraits
/// d'environnement en attente restent jusqu'a l'accuse de l'agent (une
/// purge demandee n'est jamais perdue) ; les volumes restes
/// (`environment_leftovers`) partent avec le projet, dont la suppression a
/// son propre choix de purge (`RemoveProject`).
#[tokio::test]
async fn project_deletion_keeps_pending_environment_removals() {
    let mut p = placement_setup().await;
    past_deployment(&p.state, p.staging, p.a).await;
    p.moved_and_ready().await;
    p.state.agents.disconnect(ServerId(p.a));
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(leftover_rows(&p.state, p.staging).await, 1);
    let r = send(
        &p.state,
        &p.admin,
        "DELETE",
        &format!("/api/projects/{}", p.project),
        None,
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(leftover_rows(&p.state, p.staging).await, 0);
    assert_eq!(pending_removals(&p.state, p.staging).await.len(), 1);
    let mut rx = p.state.agents.attach_channel(ServerId(p.a));
    agent_says(
        &p.state,
        p.a,
        proto::AgentToControl::State(Default::default()),
    )
    .await;
    assert_eq!(env_removals(&drain(&mut rx)).len(), 1);
}

#[tokio::test]
async fn revoke_is_refused_while_environments_are_placed() {
    let mut p = placement_setup().await;
    let owner = login(&p.state, "owner").await;
    // Production sur B ; seul staging est sur A.
    sqlx::query(
        "UPDATE environments SET server_id = $2 \
         WHERE project_id = $1::uuid AND name = 'production'",
    )
    .bind(&p.project)
    .bind(p.b)
    .execute(&p.state.db)
    .await
    .unwrap();
    let r = send(
        &p.state,
        &owner,
        "DELETE",
        &format!("/api/servers/{}", p.a),
        Some(confirmed(json!({}))),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("server_has_environments")),
        "{}",
        r.raw
    );
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("web/staging"),
        "{}",
        r.raw
    );
    let r = send(
        &p.state,
        &owner,
        "GET",
        &format!("/api/servers/{}/environments", p.a),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        r.json(),
        json!([{ "project_id": p.project, "project": "web", "environment": "staging", "moving": false }])
    );
    let server = send(
        &p.state,
        &owner,
        "GET",
        &format!("/api/servers/{}", p.a),
        None,
    )
    .await;
    assert_eq!(server.json()["environments"], 1);
    // Ligne de commande : meme refus.
    let err = control_plane::cli::admin::revoke_agent(&p.state.db, ServerId(p.a))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("web/staging"), "{err}");

    // En partance : toujours heberge.
    p.moved_and_ready().await;
    let r = send(
        &p.state,
        &owner,
        "DELETE",
        &format!("/api/servers/{}", p.a),
        Some(confirmed(json!({}))),
    )
    .await;
    assert_eq!(r.code(), json!("server_has_environments"), "{}", r.raw);
    let r = send(
        &p.state,
        &owner,
        "GET",
        &format!("/api/servers/{}/environments", p.a),
        None,
    )
    .await;
    assert_eq!(r.json()[0]["moving"], true, "{}", r.raw);
    p.state.agents.disconnect(ServerId(p.a));
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(pending_removals(&p.state, p.staging).await.len(), 1);
    // Plus rien sur A : revocation acceptee, retraits en attente oublies
    // (un serveur revoque ne se reconnecte jamais).
    let r = send(
        &p.state,
        &owner,
        "DELETE",
        &format!("/api/servers/{}", p.a),
        Some(confirmed(json!({}))),
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert!(pending_removals(&p.state, p.staging).await.is_empty());
    // Un serveur revoque n'est plus une destination.
    let r = p.start_move(p.a).await;
    assert_eq!(r.code(), json!("server_revoked"), "{}", r.raw);
}

#[tokio::test]
async fn changing_public_ip_regenerates_generated_domains() {
    let mut p = placement_setup().await;
    drain(&mut p.rx_a);
    drain(&mut p.rx_b);
    let r = send(
        &p.state,
        &p.admin,
        "PATCH",
        &format!("/api/servers/{}", p.a),
        Some(json!({ "public_ipv4": "203.0.113.50", "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        hosts_of(&p.state, p.staging).await,
        ["staging.web.203.0.113.50.sslip.io"]
    );
    let to_a = drain(&mut p.rx_a);
    assert!(
        removed_certificates(&to_a).contains(&"staging.web.198.51.100.9.sslip.io".to_string()),
        "{to_a:?}"
    );
    let routes = to_a
        .iter()
        .rev()
        .find_map(|o| match o {
            ControlToAgent::ApplyRoutes(routes) => {
                Some(routes.iter().map(|r| r.host.clone()).collect::<Vec<_>>())
            }
            _ => None,
        })
        .expect("table des routes renvoyee");
    assert!(routes.contains(&"staging.web.203.0.113.50.sslip.io".to_string()));
    let audit = audits(&p.state, "server.public_ip").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["public_ipv4"], "203.0.113.50");
    assert_eq!(audit[0]["previous_public_ipv4"], "198.51.100.9");
}

// --- Tour 2 de revue : I1, m1, m2 ----------------------------------------

/// Ordres `Restart` et `StopContainers` recus (deploiements vises).
fn restarts(orders: &[ControlToAgent]) -> Vec<Uuid> {
    orders
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::Restart { deployment_id } => Some(deployment_id.0),
            _ => None,
        })
        .collect()
}

fn stops(orders: &[ControlToAgent]) -> Vec<Uuid> {
    orders
        .iter()
        .filter_map(|o| match o {
            ControlToAgent::StopContainers { deployment_id } => Some(deployment_id.0),
            _ => None,
        })
        .collect()
}

impl Placement {
    /// `POST /api/projects/{id}/restart?env=staging`
    async fn restart(&self) -> common::api::Reply {
        send(
            &self.state,
            &self.admin,
            "POST",
            &format!("/api/projects/{}/restart?env=staging", self.project),
            None,
        )
        .await
    }

    /// Arret du premier service de `staging`.
    async fn stop_service(&self) -> common::api::Reply {
        let service: Uuid = sqlx::query_scalar(
            "SELECT id FROM services WHERE environment_id = $1 ORDER BY created_at LIMIT 1",
        )
        .bind(self.staging)
        .fetch_one(&self.state.db)
        .await
        .unwrap();
        send(
            &self.state,
            &self.admin,
            "POST",
            &format!("/api/projects/{}/services/{service}/stop", self.project),
            None,
        )
        .await
    }
}

/// Revue I1 : apres l'annulation d'un deplacement, Redemarrer et Arreter
/// visent le deploiement de l'ancien serveur, qui sert de nouveau ; rien ne
/// part vers le serveur abandonne (en cours de vidage, P05).
#[tokio::test]
async fn cancel_then_restart_targets_the_old_server() {
    let mut p = placement_setup().await;
    let on_a = past_deployment(&p.state, p.staging, p.a).await;
    p.moved_and_ready().await;
    let r = p.cancel().await;
    assert_eq!(r.status, 204, "{}", r.raw);
    drain(&mut p.rx_a);
    drain(&mut p.rx_b);

    let r = p.restart().await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(restarts(&drain(&mut p.rx_a)), vec![on_a]);
    assert!(
        drain(&mut p.rx_b).is_empty(),
        "rien vers le serveur abandonne"
    );

    // Revue I2 : la liste des services et le badge « actuel » designent
    // aussi le deploiement d'A.
    let r = send(
        &p.state,
        &p.admin,
        "GET",
        &format!("/api/projects/{}/services?env=staging", p.project),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()[0]["deployment_id"], on_a.to_string(), "{}", r.raw);
    let r = send(
        &p.state,
        &p.admin,
        "GET",
        &format!("/api/deployments?project={}&environment=staging", p.project),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let current: Vec<String> = r
        .json()
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["current"] == true)
        .map(|d| d["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(current, vec![on_a.to_string()], "{}", r.raw);

    let r = p.stop_service().await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(r.json()["deployment_id"], on_a.to_string());
    assert_eq!(stops(&drain(&mut p.rx_a)), vec![on_a]);
    assert!(
        drain(&mut p.rx_b).is_empty(),
        "rien vers le serveur abandonne"
    );
    // Le statut decrit le serveur qui sert : A.
    let view = view_of(&p.state, &p.admin, &p.project, "staging").await;
    assert_eq!(view["status"], "stopped", "{view}");
    // Revue I2 : meme statut dans l'apercu et dans la fiche du projet.
    let r = send(
        &p.state,
        &p.admin,
        "GET",
        &format!("/api/projects/{}/overview?env=staging", p.project),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["status"], "stopped", "{}", r.raw);
    let r = send(
        &p.state,
        &p.admin,
        "GET",
        &format!("/api/projects/{}", p.project),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let staging = r.json()["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "staging")
        .cloned()
        .unwrap();
    assert_eq!(staging["status"], "stopped", "{staging}");
}

/// Revue I2 : statut d'un projet (sa production) quand le dernier succes
/// a ete fait sur un serveur quitte (deplacement annule) : il decrit le
/// deploiement d'A, qui sert, pas celui de B.
#[tokio::test]
async fn project_status_ignores_a_success_on_an_abandoned_server() {
    let p = placement_setup().await;
    let production: Uuid = sqlx::query_scalar(
        "SELECT id FROM environments WHERE project_id = $1::uuid AND name = 'production'",
    )
    .bind(&p.project)
    .fetch_one(&p.state.db)
    .await
    .unwrap();
    let on_a = past_deployment(&p.state, production, p.a).await;
    // Succes plus recent sur B, serveur quitte (la production est sur A).
    sqlx::query(
        "INSERT INTO deployments (id, project_id, environment_id, trigger, server_id, status, \
         created_at, started_at, finished_at, deploy_sent_at) \
         SELECT $1, project_id, id, 'manual', $2, 'success', now(), now(), now(), now() \
         FROM environments WHERE id = $3",
    )
    .bind(Uuid::new_v4())
    .bind(p.b)
    .bind(production)
    .execute(&p.state.db)
    .await
    .unwrap();
    sqlx::query("UPDATE services SET stopped_deployment = $1 WHERE environment_id = $2")
        .bind(on_a)
        .bind(production)
        .execute(&p.state.db)
        .await
        .unwrap();
    let r = send(
        &p.state,
        &p.admin,
        "GET",
        &format!("/api/projects/{}", p.project),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["status"], "stopped", "{}", r.raw);
    let r = send(&p.state, &p.admin, "GET", "/api/projects", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let listed = r.json().as_array().unwrap()[0].clone();
    assert_eq!(listed["status"], "stopped", "{listed}");
}

/// Revue m9 (decision) : pendant un deplacement, Redemarrer et Arreter
/// visent le deploiement servi le plus recent parmi les deux serveurs :
/// l'ancien tant que rien n'a reussi sur le nouveau, puis le nouveau (le
/// panneau doit dire que l'ancien sert encore jusqu'a la fin).
#[tokio::test]
async fn restart_during_a_move_targets_the_latest_serving_server() {
    let mut p = placement_setup().await;
    let on_a = past_deployment(&p.state, p.staging, p.a).await;
    let r = p.start_move(p.b).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    drain(&mut p.rx_a);
    drain(&mut p.rx_b);
    let r = p.restart().await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(restarts(&drain(&mut p.rx_a)), vec![on_a]);
    assert!(restarts(&drain(&mut p.rx_b)).is_empty());

    run_jobs(&p.state).await;
    let launched = launches(&drain(&mut p.rx_b));
    succeed(&p.state, p.b, launched[0]).await;
    drain(&mut p.rx_a);
    drain(&mut p.rx_b);
    let r = p.restart().await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(restarts(&drain(&mut p.rx_b)), vec![launched[0]]);
    assert!(restarts(&drain(&mut p.rx_a)).is_empty());
}

/// Revue m2 : un geste refuse est refuse avant la demande du mot de passe ;
/// un mauvais mot de passe sur un geste refuse ne coute aucun essai (rien
/// d'audite en echec de confirmation).
#[tokio::test]
async fn refused_gestures_never_check_the_password() {
    let p = placement_setup().await;
    let r = send(
        &p.state,
        &p.admin,
        "POST",
        &p.path("/move"),
        Some(json!({ "server_id": p.a, "password": "mauvais" })),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("same_server")),
        "{}",
        r.raw
    );
    let r = send(
        &p.state,
        &p.admin,
        "DELETE",
        &format!("/api/projects/{}/environments/production", p.project),
        Some(json!({ "purge_volumes": false, "password": "mauvais" })),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("production_environment")),
        "{}",
        r.raw
    );
    let r = send(
        &p.state,
        &p.admin,
        "POST",
        &p.path("/move/finish"),
        Some(json!({ "purge_volumes": false, "password": "mauvais" })),
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("not_moving")),
        "{}",
        r.raw
    );
    let failures: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action LIKE 'environment.%failure'",
    )
    .fetch_one(&p.state.db)
    .await
    .unwrap();
    assert_eq!(failures, 0, "aucun essai de mot de passe consomme");
}

/// Revue m1 : un retrait sans purge envoye, puis fusionne avec une
/// suppression qui exige la purge. L'accuse qui suit peut etre celui du
/// premier ordre : il ne clot pas la demande et ne note pas les volumes
/// purges ; l'ordre avec purge est renvoye, et seul l'accuse suivant clot.
#[tokio::test]
async fn an_early_ack_never_closes_a_removal_that_now_purges() {
    let mut p = placement_setup().await;
    past_deployment(&p.state, p.staging, p.a).await;
    p.moved_and_ready().await;
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(env_removals(&drain(&mut p.rx_a)).len(), 1);
    let r = send(
        &p.state,
        &p.admin,
        "DELETE",
        &p.path(""),
        Some(confirmed(json!({ "purge_volumes": true }))),
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let sent = env_removals(&drain(&mut p.rx_a));
    assert_eq!(sent.len(), 1);
    assert!(sent[0].1, "ordre renvoye avec la purge");
    let purged = |state: AppState, env: Uuid, server: Uuid| async move {
        let at: Option<Option<String>> = sqlx::query_scalar(
            "SELECT purged_at::text FROM environment_leftovers \
             WHERE environment_id = $1 AND server_id = $2",
        )
        .bind(env)
        .bind(server)
        .fetch_optional(&state.db)
        .await
        .unwrap();
        at.flatten().is_some()
    };

    // Premier accuse : peut-etre celui de l'ordre sans purge.
    agent_says(&p.state, p.a, environment_removed(p.staging)).await;
    assert_eq!(
        pending_removals(&p.state, p.staging)
            .await
            .into_iter()
            .filter(|r| r.0 == p.a)
            .collect::<Vec<_>>(),
        vec![(p.a, true, "deleted".to_string())]
    );
    assert!(!purged(p.state.clone(), p.staging, p.a).await);
    let resent = env_removals(&drain(&mut p.rx_a));
    assert_eq!(resent.len(), 1, "ordre avec purge renvoye");
    assert!(resent[0].1);

    // Accuse suivant : la purge est faite.
    agent_says(&p.state, p.a, environment_removed(p.staging)).await;
    assert!(
        pending_removals(&p.state, p.staging)
            .await
            .iter()
            .all(|r| r.0 != p.a)
    );
    assert!(purged(p.state.clone(), p.staging, p.a).await);
}

// --- Etat d'un deplacement (tache 12, bandeau du panneau) ------------------

/// Resolveur de test : reponses fixees par nom, pannes, noms qui ne
/// repondent pas avant [`MoveDns::release`] (comme un `getaddrinfo` lent) ;
/// compte les resolutions.
#[derive(Default)]
struct MoveDns {
    answers: std::sync::Mutex<Vec<(String, Vec<std::net::IpAddr>)>>,
    failing: std::sync::Mutex<Vec<String>>,
    hanging: std::sync::Mutex<Vec<String>>,
    calls: std::sync::atomic::AtomicUsize,
    /// Vrai : les noms lents repondent enfin.
    released: std::sync::Mutex<bool>,
    wake: std::sync::Condvar,
    /// Resolutions bloquantes rendues.
    returned: std::sync::atomic::AtomicUsize,
}

impl MoveDns {
    fn set(&self, host: &str, ips: &[&str]) {
        self.answers.lock().unwrap().push((
            host.into(),
            ips.iter().map(|i| i.parse().unwrap()).collect(),
        ));
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn returned(&self) -> usize {
        self.returned.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Les noms lents repondent (fin de test : aucun fil laisse bloque ;
    /// sans appel, ils repondent d'eux-memes au bout de 60 s).
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }

    fn answer(&self, host: &str) -> std::io::Result<Vec<std::net::IpAddr>> {
        if self.failing.lock().unwrap().iter().any(|h| h == host) {
            return Err(std::io::Error::other("panne du resolveur"));
        }
        Ok(self
            .answers
            .lock()
            .unwrap()
            .iter()
            .find(|(h, _)| h == host)
            .map(|(_, ips)| ips.clone())
            .unwrap_or_default())
    }
}

impl control_plane::domain::domains::DnsResolver for MoveDns {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = std::io::Result<Vec<std::net::IpAddr>>> + Send + 'a>,
    > {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let hang = self.hanging.lock().unwrap().iter().any(|h| h == host);
        let fail = self.failing.lock().unwrap().iter().any(|h| h == host);
        let found = self
            .answers
            .lock()
            .unwrap()
            .iter()
            .find(|(h, _)| h == host)
            .map(|(_, ips)| ips.clone())
            .unwrap_or_default();
        Box::pin(async move {
            if hang {
                std::future::pending::<()>().await;
            }
            if fail {
                return Err(std::io::Error::other("panne du resolveur"));
            }
            Ok(found)
        })
    }

    fn resolve_blocking(&self, host: &str) -> std::io::Result<Vec<std::net::IpAddr>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.hanging.lock().unwrap().iter().any(|h| h == host) {
            let released = self.released.lock().unwrap();
            let _ = self
                .wake
                .wait_timeout_while(released, Duration::from_secs(60), |r| !*r)
                .unwrap();
        }
        let found = self.answer(host);
        self.returned
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        found
    }
}

/// Domaine personnalise `host` de l'environnement, insere directement.
async fn add_domain(state: &AppState, environment: Uuid, host: &str) {
    sqlx::query(
        "INSERT INTO domains (id, project_id, environment_id, host, dns_status) \
         SELECT $1, project_id, id, $3, 'ok' FROM environments WHERE id = $2",
    )
    .bind(Uuid::new_v4())
    .bind(environment)
    .bind(host)
    .execute(&state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn move_status_reports_the_new_server_deployment_and_dns() {
    let mut p = placement_setup().await;
    let dns = std::sync::Arc::new(MoveDns::default());
    // A : 198.51.100.9 (ancien), B : 203.0.113.20 (nouveau).
    dns.set("neuf.example.com", &["203.0.113.20"]);
    dns.set("ancien.example.com", &["198.51.100.9"]);
    dns.set("moitie.example.com", &["198.51.100.9", "203.0.113.20"]);
    dns.set("ailleurs.example.com", &["192.0.2.50"]);
    dns.failing.lock().unwrap().push("panne.example.com".into());
    p.state.dns = dns.clone();
    for host in [
        "neuf.example.com",
        "ancien.example.com",
        "moitie.example.com",
        "ailleurs.example.com",
        "panne.example.com",
        "vide.example.com",
    ] {
        add_domain(&p.state, p.staging, host).await;
    }

    // Hors deplacement : rien a montrer, et aucune resolution.
    let r = send(&p.state, &p.admin, "GET", &p.path("/move"), None).await;
    assert_eq!(
        (r.status, r.code()),
        (409, json!("not_moving")),
        "{}",
        r.raw
    );
    assert_eq!(dns.calls(), 0);

    let r = p.start_move(p.b).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let (id, number): (Uuid, i64) =
        sqlx::query_as("SELECT id, number FROM deployments WHERE environment_id = $1")
            .bind(p.staging)
            .fetch_one(&p.state.db)
            .await
            .unwrap();

    let r = send(&p.state, &p.admin, "GET", &p.path("/move"), None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let v = r.json();
    assert_eq!(v["deployment"]["id"], id.to_string(), "{v}");
    assert_eq!(v["deployment"]["number"], number);
    assert_eq!(v["deployment"]["status"], "queued");
    let domains: Vec<(String, bool, Value)> = v["domains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["host"].as_str().unwrap().to_string(),
                d["generated"].as_bool().unwrap(),
                d["dns"].clone(),
            )
        })
        .collect();
    assert_eq!(
        domains,
        vec![
            // Domaine genere d'abord, sans resolution.
            (
                "staging.web.198.51.100.9.sslip.io".to_string(),
                true,
                Value::Null
            ),
            ("ailleurs.example.com".into(), false, json!("elsewhere")),
            ("ancien.example.com".into(), false, json!("old")),
            // Bascule en cours (A ancien et A nouveau) : encore l'ancien.
            ("moitie.example.com".into(), false, json!("old")),
            ("neuf.example.com".into(), false, json!("new")),
            // Panne du resolveur : inconnu, jamais un verdict.
            ("panne.example.com".into(), false, json!("unknown")),
            // Aucun enregistrement : ni l'un ni l'autre.
            ("vide.example.com".into(), false, json!("elsewhere")),
        ]
    );
    // Seuls les domaines personnalises sont resolus.
    assert_eq!(dns.calls(), 6);

    run_jobs(&p.state).await;
    let launched = launches(&drain(&mut p.rx_b));
    assert_eq!(launched, vec![id]);
    succeed(&p.state, p.b, id).await;
    let r = send(&p.state, &p.admin, "GET", &p.path("/move"), None).await;
    assert_eq!(r.json()["deployment"]["status"], "success", "{}", r.raw);

    // Termine : plus de deplacement.
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let r = send(&p.state, &p.admin, "GET", &p.path("/move"), None).await;
    assert_eq!((r.status, r.code()), (409, json!("not_moving")));
}

#[tokio::test]
async fn move_status_is_readable_by_a_viewer_and_bounded() {
    use control_plane::http::environments::{MOVE_DNS_DEADLINE, MOVE_DNS_LIMIT};
    let mut p = placement_setup().await;
    let dns = std::sync::Arc::new(MoveDns::default());
    dns.hanging
        .lock()
        .unwrap()
        .push("a-lent.example.com".into());
    add_domain(&p.state, p.staging, "a-lent.example.com").await;
    for i in 0..MOVE_DNS_LIMIT + 4 {
        let host = format!("d{i:03}.example.com");
        dns.set(&host, &["203.0.113.20"]);
        add_domain(&p.state, p.staging, &host).await;
    }
    p.state.dns = dns.clone();
    let r = p.start_move(p.b).await;
    assert_eq!(r.status, 202, "{}", r.raw);

    let viewer = login(&p.state, "viewer").await;
    let started = std::time::Instant::now();
    let r = send(&p.state, &viewer, "GET", &p.path("/move"), None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    // Delai borne : un nom qui ne repond pas ne retient pas la reponse.
    assert!(
        started.elapsed() < MOVE_DNS_DEADLINE + Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(dns.calls(), MOVE_DNS_LIMIT, "resolutions plafonnees");
    let v = r.json();
    let custom: Vec<&Value> = v["domains"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["generated"] == false)
        .collect();
    assert_eq!(custom.len(), MOVE_DNS_LIMIT + 5, "tous les domaines listes");
    assert_eq!(custom[0]["host"], "a-lent.example.com");
    assert_eq!(custom[0]["dns"], "unknown", "delai depasse : inconnu");
    let new = custom.iter().filter(|d| d["dns"] == "new").count();
    assert_eq!(new, MOVE_DNS_LIMIT - 1);
    // Au-dela du plafond : non resolus, inconnus.
    assert!(
        custom[MOVE_DNS_LIMIT..]
            .iter()
            .all(|d| d["dns"] == "unknown")
    );

    // Controle d'acces objet : environnement d'un autre projet introuvable.
    let other = image_project(&p.state, &p.admin, "autre", p.a).await;
    let r = send(
        &p.state,
        &viewer,
        "GET",
        &format!("/api/projects/{other}/environments/staging/move"),
        None,
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
    dns.release();
}

// --- Suivis de la tranche 2 (P13a) -----------------------------------------

/// Etat du certificat du domaine genere de l'environnement.
async fn generated_cert_status(state: &AppState, environment: Uuid) -> String {
    sqlx::query_scalar("SELECT cert_status FROM domains WHERE environment_id = $1 AND generated")
        .bind(environment)
        .fetch_one(&state.db)
        .await
        .unwrap()
}

/// Taches d'emission ACME en file et dues maintenant (identifiants).
async fn immediate_acme_jobs(state: &AppState) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT id FROM jobs WHERE kind = 'acme_issue' AND status = 'queued' \
         AND run_at <= now() ORDER BY id",
    )
    .fetch_all(&state.db)
    .await
    .unwrap()
}

/// Identifiant du domaine genere de l'environnement.
async fn generated_id(state: &AppState, environment: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT id FROM domains WHERE environment_id = $1 AND generated")
        .bind(environment)
        .fetch_one(&state.db)
        .await
        .unwrap()
}

/// IP changee par le PATCH des serveurs : domaine genere recree, premiere
/// emission reportee ; deux PATCH successifs ne lancent aucune commande ACME
/// immediate. Seule la fin d'un deplacement demande le certificat tout de
/// suite (revue P13a, I2).
#[tokio::test]
async fn only_a_confirmed_move_issues_the_generated_certificate_at_once() {
    let mut p = placement_setup().await;
    let before = immediate_acme_jobs(&p.state).await;
    for ip in ["203.0.113.50", "198.51.100.9"] {
        let r = send(
            &p.state,
            &p.admin,
            "PATCH",
            &format!("/api/servers/{}", p.a),
            Some(json!({ "public_ipv4": ip, "password": PASSWORD.as_str() })),
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.raw);
        assert_eq!(
            hosts_of(&p.state, p.staging).await,
            [format!("staging.web.{ip}.sslip.io")]
        );
        assert_eq!(generated_cert_status(&p.state, p.staging).await, "none");
    }
    let new: Vec<Uuid> = immediate_acme_jobs(&p.state)
        .await
        .into_iter()
        .filter(|j| !before.contains(j))
        .collect();
    assert!(new.is_empty(), "commandes ACME immediates : {new:?}");

    p.moved_and_ready().await;
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(
        hosts_of(&p.state, p.staging).await,
        ["staging.web.203.0.113.20.sslip.io"]
    );
    assert_eq!(generated_cert_status(&p.state, p.staging).await, "issuing");
}

/// Seule l'IPv6 change (l'hote sslip.io est bati sur l'IPv4) : le domaine
/// genere n'est pas recree (meme identifiant, meme certificat) et aucune
/// emission n'est demandee.
#[tokio::test]
async fn ipv6_only_change_keeps_the_generated_domain() {
    let p = placement_setup().await;
    let id = generated_id(&p.state, p.staging).await;
    let host = hosts_of(&p.state, p.staging).await;
    let before = immediate_acme_jobs(&p.state).await;
    let all_before: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind = 'acme_issue'")
        .fetch_one(&p.state.db)
        .await
        .unwrap();
    let r = send(
        &p.state,
        &p.admin,
        "PATCH",
        &format!("/api/servers/{}", p.a),
        Some(json!({ "public_ipv6": "2001:db8::5", "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(generated_id(&p.state, p.staging).await, id, "domaine garde");
    assert_eq!(hosts_of(&p.state, p.staging).await, host);
    assert_eq!(immediate_acme_jobs(&p.state).await, before);
    let all_after: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind = 'acme_issue'")
        .fetch_one(&p.state.db)
        .await
        .unwrap();
    assert_eq!(all_after, all_before, "aucune tache d'emission");
}

/// Etat du service de l'environnement `env` (liste des services).
async fn service_state(p: &Placement, env: &str) -> Value {
    let r = send(
        &p.state,
        &p.admin,
        "GET",
        &format!("/api/projects/{}/services?env={env}", p.project),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    r.json()
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["environment"] == env)
        .map(|s| s["state"].clone())
        .unwrap_or_else(|| panic!("service de {env} absent : {}", r.raw))
}

async fn mark_failed(state: &AppState, deployment: Uuid) {
    sqlx::query("UPDATE deployments SET status = 'failed' WHERE id = $1")
        .bind(deployment)
        .execute(&state.db)
        .await
        .unwrap();
}

/// `last_failed` des services : seul compte un echec sur le serveur qui
/// sert l'environnement (`environments::served`), pas sur un serveur quitte.
#[tokio::test]
async fn service_failure_counts_only_on_the_serving_server() {
    let p = placement_setup().await;
    assert_eq!(service_state(&p, "staging").await, "none");
    // Echec sur B, que staging n'occupe pas (deplacement annule) : ignore.
    let on_b = past_deployment(&p.state, p.staging, p.b).await;
    mark_failed(&p.state, on_b).await;
    assert_eq!(service_state(&p, "staging").await, "none");
    // Echec sur A, son serveur : signale.
    let on_a = past_deployment(&p.state, p.staging, p.a).await;
    mark_failed(&p.state, on_a).await;
    assert_eq!(service_state(&p, "staging").await, "failed");
}

/// Retrait renvoye (reconnexion) : les deploiements nettoyes depuis la
/// demande ne sont plus listes.
#[tokio::test]
async fn resent_removal_skips_cleaned_deployments() {
    let mut p = placement_setup().await;
    let old = past_deployment(&p.state, p.staging, p.a).await;
    let older = past_deployment(&p.state, p.staging, p.a).await;
    p.moved_and_ready().await;
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let mut sent = env_removals(&drain(&mut p.rx_a));
    for (_, _, list) in &mut sent {
        list.sort();
    }
    let mut both = vec![old, older];
    both.sort();
    assert_eq!(sent, vec![(p.staging, false, both)]);

    sqlx::query("UPDATE deployments SET cleaned_at = now() WHERE id = $1")
        .bind(older)
        .execute(&p.state.db)
        .await
        .unwrap();
    control_plane::domain::environments::send_removals(&p.state, p.a)
        .await
        .unwrap();
    assert_eq!(
        env_removals(&drain(&mut p.rx_a)),
        vec![(p.staging, false, vec![old])]
    );
}

/// Fusion de deux demandes de retrait (fin de deplacement puis suppression) :
/// un deploiement nettoye entre-temps sort de la liste fusionnee.
#[tokio::test]
async fn merged_removal_drops_cleaned_deployments() {
    let mut p = placement_setup().await;
    let kept = past_deployment(&p.state, p.staging, p.a).await;
    let cleaned = past_deployment(&p.state, p.staging, p.a).await;
    p.moved_and_ready().await;
    let r = p.finish(false).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    drain(&mut p.rx_a);
    sqlx::query("UPDATE deployments SET cleaned_at = now() WHERE id = $1")
        .bind(cleaned)
        .execute(&p.state.db)
        .await
        .unwrap();

    let r = send(
        &p.state,
        &p.admin,
        "DELETE",
        &p.path(""),
        Some(confirmed(json!({ "purge_volumes": true }))),
    )
    .await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let stored: Vec<Uuid> = sqlx::query_scalar(
        "SELECT unnest(deployments) FROM environment_removals \
         WHERE environment_id = $1 AND server_id = $2",
    )
    .bind(p.staging)
    .bind(p.a)
    .fetch_all(&p.state.db)
    .await
    .unwrap();
    assert_eq!(stored, vec![kept]);
    // Environnement supprime (deploiements partis en cascade) : la liste
    // envoyee garde ce qui n'a pas ete nettoye.
    assert_eq!(
        env_removals(&drain(&mut p.rx_a)),
        vec![(p.staging, true, vec![kept])]
    );
}

/// Deux lectures rapprochees de l'etat d'un deplacement ne relancent pas
/// les resolutions ; un domaine ajoute, si.
#[tokio::test]
async fn move_status_reuses_recent_resolutions() {
    let mut p = placement_setup().await;
    let dns = std::sync::Arc::new(MoveDns::default());
    dns.set("neuf.example.com", &["203.0.113.20"]);
    dns.set("ancien.example.com", &["198.51.100.9"]);
    p.state.dns = dns.clone();
    add_domain(&p.state, p.staging, "neuf.example.com").await;
    add_domain(&p.state, p.staging, "ancien.example.com").await;
    let r = p.start_move(p.b).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let viewer = login(&p.state, "viewer").await;

    let first = send(&p.state, &viewer, "GET", &p.path("/move"), None).await;
    assert_eq!(first.status, 200, "{}", first.raw);
    assert_eq!(dns.calls(), 2);
    let second = send(&p.state, &viewer, "GET", &p.path("/move"), None).await;
    assert_eq!(second.status, 200, "{}", second.raw);
    assert_eq!(dns.calls(), 2, "resolutions reprises du cache");
    assert_eq!(first.json()["domains"], second.json()["domains"]);

    add_domain(&p.state, p.staging, "autre.example.com").await;
    let third = send(&p.state, &viewer, "GET", &p.path("/move"), None).await;
    assert_eq!(third.status, 200, "{}", third.raw);
    assert_eq!(dns.calls(), 5, "liste changee : nouvelle resolution");
}

/// Plafond global des resolutions en cours, toutes requetes confondues :
/// une resolution lente garde sa place apres le delai de la requete, jusqu'a
/// son vrai retour ; un resultat incomplet n'est pas garde en cache.
#[tokio::test]
async fn move_status_resolutions_are_capped_globally() {
    use control_plane::http::environments::{MOVE_DNS_DEADLINE, MoveDnsLimits};
    let mut p = placement_setup().await;
    let dns = std::sync::Arc::new(MoveDns::default());
    for host in ["a.example.com", "b.example.com", "c.example.com"] {
        dns.hanging.lock().unwrap().push(host.into());
        add_domain(&p.state, p.staging, host).await;
    }
    p.state.dns = dns.clone();
    let limits = std::sync::Arc::new(MoveDnsLimits::new(2));
    p.state.move_dns = limits.clone();
    let qa = image_environment(&p.state, &p.admin, &p.project, "qa", p.a).await;
    add_domain(&p.state, qa, "d.example.com").await;
    let r = p.start_move(p.b).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let r = send(
        &p.state,
        &p.admin,
        "POST",
        &format!("/api/projects/{}/environments/qa/move", p.project),
        Some(confirmed(json!({ "server_id": p.b }))),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.raw);

    let started = std::time::Instant::now();
    let r = send(&p.state, &p.admin, "GET", &p.path("/move"), None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert!(started.elapsed() < MOVE_DNS_DEADLINE + Duration::from_secs(3));
    assert_eq!(dns.calls(), 2, "deux places seulement");
    // Les deux places sont encore prises : l'autre environnement attend
    // sans rien lancer, et son domaine reste inconnu.
    let r = send(
        &p.state,
        &p.admin,
        "GET",
        &format!("/api/projects/{}/environments/qa/move", p.project),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(dns.calls(), 2);
    let custom: Vec<Value> = r.json()["domains"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["generated"] == false)
        .cloned()
        .collect();
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0]["dns"], "unknown");
    // Delai de la premiere requete depasse depuis longtemps : les deux
    // resolutions lentes n'ont pas rendu la main et gardent leur place.
    assert!(started.elapsed() > MOVE_DNS_DEADLINE);
    assert_eq!(dns.returned(), 0, "resolutions lentes toujours en cours");

    assert_eq!(limits.available(), 0, "les deux places restent prises");

    // Retour reel des resolutions : les places se liberent (attente de
    // l'etat, pas d'un delai : la place est rendue juste apres le retour).
    dns.release();
    wait_free(&limits, 2).await;
    assert_eq!(dns.returned(), 2);
    let r = send(
        &p.state,
        &p.admin,
        "GET",
        &format!("/api/projects/{}/environments/qa/move", p.project),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        dns.calls(),
        3,
        "place rendue : l'autre environnement resout"
    );
    // Resultat incomplet de staging non garde : la lecture suivante retente.
    // Deux places au depart de la lecture : au moins deux noms resolus ; un
    // troisieme si une resolution, qui repond vite, a deja rendu sa place
    // quand la boucle le demande (le plafond borne les resolutions en
    // cours, pas les noms d'une lecture).
    wait_free(&limits, 2).await;
    let r = send(&p.state, &p.admin, "GET", &p.path("/move"), None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let calls = dns.calls();
    assert!((5..=6).contains(&calls), "staging retente : {calls}");
    wait_free(&limits, 2).await;
}

/// Attend que `n` places soient libres (au plus 5 s).
async fn wait_free(limits: &control_plane::http::environments::MoveDnsLimits, n: usize) {
    for _ in 0..250 {
        if limits.available() == n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("places libres : {} au lieu de {n}", limits.available());
}
