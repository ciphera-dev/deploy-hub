mod common;

use common::api::{Req, call};
use control_plane::auth::password;
use control_plane::state::AppState;
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "correct horse battery staple";

async fn user(state: &AppState, email: &str, role: &str) {
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) VALUES ($1, $2, $3, $4, 'Test', now())",
    )
    .bind(Uuid::new_v4())
    .bind(email)
    .bind(password::hash(PASSWORD).unwrap())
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
            body: Some(json!({ "email": email, "password": PASSWORD })),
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

fn git_project(name: &str) -> Value {
    json!({
        "name": name,
        "source": { "type": "git", "repository": "https://github.com/ciphera/web", "branch": "main" },
        "build": { "kind": "railpack" }
    })
}

#[tokio::test]
async fn create_project_creates_production_env() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;

    let r = send(
        &state,
        &dev,
        "POST",
        "/api/projects",
        Some(git_project("acme-web")),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let project = r.json();
    assert_eq!(project["name"], "acme-web");
    // Depot normalise en `proprietaire/nom`.
    assert_eq!(project["source"]["repository"], "ciphera/web");
    assert_eq!(project["source"]["branch"], "main");
    assert_eq!(project["build"]["kind"], "railpack");
    assert_eq!(project["status"], "none");
    let envs = project["environments"].as_array().unwrap();
    assert_eq!(envs.len(), 1);
    assert_eq!(envs[0]["name"], "production");
    let services = project["services"].as_array().unwrap();
    assert_eq!(services.len(), 1);
    assert_eq!(services[0]["name"], "acme-web");
    assert_eq!(services[0]["environment"], "production");

    let id = project["id"].as_str().unwrap();
    let got = send(&state, &dev, "GET", &format!("/api/projects/{id}"), None).await;
    assert_eq!(got.status, 200, "{}", got.raw);
    // La creation rend aussi les bases creees avec le projet (aucune ici).
    let mut created = project.clone();
    assert_eq!(created["databases"], json!([]));
    created.as_object_mut().unwrap().remove("databases");
    assert_eq!(got.json(), created);

    let list = send(&state, &dev, "GET", "/api/projects", None)
        .await
        .json();
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], project["id"]);
    assert_eq!(list[0]["environment"], "production");
    assert_eq!(list[0]["services"], 1);
    assert_eq!(list[0]["source"]["repository"], "ciphera/web");

    // Meme nom : 409.
    let dup = send(
        &state,
        &dev,
        "POST",
        "/api/projects",
        Some(git_project("acme-web")),
    )
    .await;
    assert_eq!(dup.status, 409, "{}", dup.raw);
    assert_eq!(dup.code(), "name_taken");
}

fn compose_project(name: &str) -> Value {
    json!({
        "name": name,
        "source": { "type": "git", "repository": "acme/shop", "branch": "main" },
        "build": { "kind": "compose", "path": "docker-compose.yml", "service": "frontend" }
    })
}

/// Assistant : le projet est cree avec son port interne et ses variables
/// (secret chiffre, jamais renvoye ni audite en clair).
#[tokio::test]
async fn create_project_with_port_and_variables() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let mut body = compose_project("app-e");
    body["internal_port"] = json!(80);
    body["variables"] = json!([
        { "key": "POSTGRES_USER", "value": "app-e", "secret": false },
        { "key": "POSTGRES_PASSWORD", "value": "mot-de-passe-sentinelle", "secret": true }
    ]);
    let r = send(&state, &dev, "POST", "/api/projects", Some(body)).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert!(!r.raw.contains("sentinelle"));
    let id = r.json()["id"].as_str().unwrap().to_string();

    let port: Option<i32> = sqlx::query_scalar(
        "SELECT s.internal_port FROM services s JOIN environments e ON e.id = s.environment_id \
         WHERE e.project_id = $1::uuid",
    )
    .bind(&id)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(port, Some(80));

    let vars = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{id}/variables"),
        None,
    )
    .await;
    assert_eq!(vars.status, 200, "{}", vars.raw);
    let list = vars.json();
    let get = |k: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == k)
            .cloned()
            .unwrap()
    };
    assert_eq!(get("POSTGRES_USER")["value"], "app-e");
    assert_eq!(get("POSTGRES_PASSWORD")["secret"], true);
    assert_eq!(get("POSTGRES_PASSWORD")["value"], Value::Null);
    let sealed: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT v.value_sealed FROM project_variables v JOIN environments e ON e.id = v.environment_id \
         WHERE e.project_id = $1::uuid AND v.key = 'POSTGRES_PASSWORD'",
    )
    .bind(&id)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert!(sealed.is_some_and(|b| !b.windows(11).any(|w| w == b"sentinelle-")));
    let audit: Vec<String> =
        sqlx::query_scalar("SELECT detail::text FROM audit_events WHERE action LIKE 'variable.%'")
            .fetch_all(&state.db)
            .await
            .unwrap();
    assert!(!audit.is_empty());
    assert!(audit.iter().all(|d| !d.contains("sentinelle")), "{audit:?}");
}

#[tokio::test]
async fn create_project_variables_and_port_are_validated() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    for (field, value) in [
        ("internal_port", json!(0)),
        ("internal_port", json!(70000)),
        (
            "variables",
            json!([{ "key": "bad-key", "value": "x", "secret": false }]),
        ),
        (
            "variables",
            json!([
                { "key": "A", "value": "1", "secret": false },
                { "key": "A", "value": "2", "secret": false }
            ]),
        ),
        (
            "variables",
            json!([{ "key": "S", "value": "", "secret": true }]),
        ),
        (
            "variables",
            Value::Array(
                (0..201)
                    .map(|i| json!({ "key": format!("K{i}"), "value": "v", "secret": false }))
                    .collect(),
            ),
        ),
    ] {
        let mut body = compose_project("refuse");
        body[field] = value;
        let r = send(&state, &dev, "POST", "/api/projects", Some(body)).await;
        assert_eq!(r.status, 422, "{field} : {}", r.raw);
    }
    // Rien n'a ete cree.
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM projects")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

/// Variables de l'environnement `production` du projet, secrets dechiffres.
async fn resolved(state: &AppState, project: &str) -> Vec<(String, String)> {
    use control_plane::domain::variables;
    let project = Uuid::parse_str(project).unwrap();
    let env: Uuid = sqlx::query_scalar(
        "SELECT id FROM environments WHERE project_id = $1 AND name = 'production'",
    )
    .bind(project)
    .fetch_one(&state.db)
    .await
    .unwrap();
    let mut conn = state.db.acquire().await.unwrap();
    variables::resolve_env(&mut conn, &state.secrets, project, env, "production")
        .await
        .unwrap()
        .iter()
        .map(|v| (v.key.clone(), v.value.expose().to_string()))
        .collect()
}

/// C9 : « Projet neuf ». Les secrets demandes en `generate` sont generes par
/// le serveur au format demande, enregistres en secret, jamais renvoyes ni
/// audites en clair ; une variable `provide` laissee vide n'est jamais
/// generee (creee vide, comme avant C9) ; `default` vide n'est pas creee.
#[tokio::test]
async fn create_project_generates_secret_variables() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let mut body = compose_project("app-a");
    body["variables"] = json!([
        { "key": "JWT_SECRET", "secret": true, "mode": "generate",
          "generate": { "kind": "hex", "length": 32 } },
        { "key": "POSTGRES_PASSWORD", "secret": true, "mode": "generate",
          "generate": { "kind": "alnum", "length": 40 } },
        { "key": "INSTANCE_ID", "secret": true, "mode": "generate",
          "generate": { "kind": "uuid", "length": 16 } },
        { "key": "SESSION_SECRET", "secret": true, "mode": "generate",
          "generate": { "kind": "base64url", "length": 32 } },
        { "key": "NODE_ENV", "value": "production", "secret": false, "mode": "default" },
        { "key": "RESEND_API_KEY", "value": "", "secret": false, "mode": "provide" },
        { "key": "LOG_LEVEL", "value": "", "secret": false, "mode": "default" },
        // Sans `mode` (client d'avant C9) : `provide`, comme avant.
        { "key": "SMTP_HOST", "value": "", "secret": false }
    ]);
    // Secret genere utilise par un argument de build : confirmation encore
    // demandee (et acceptee).
    body["build_arg_confirmations"] = json!([{ "arg": "JWT_SECRET", "variable": "JWT_SECRET" }]);
    let r = send(&state, &dev, "POST", "/api/projects", Some(body)).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let id = r.json()["id"].as_str().unwrap().to_string();

    let vars = resolved(&state, &id).await;
    let get = |k: &str| {
        vars.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| panic!("{k} absente"))
    };
    let jwt = get("JWT_SECRET");
    assert_eq!(jwt.len(), 64);
    assert!(
        jwt.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    let pw = get("POSTGRES_PASSWORD");
    assert_eq!(pw.len(), 40);
    assert!(pw.bytes().all(|b| b.is_ascii_alphanumeric()));
    let instance = get("INSTANCE_ID");
    assert_eq!(Uuid::parse_str(&instance).unwrap().get_version_num(), 4);
    let session = get("SESSION_SECRET");
    assert_eq!(session.len(), 43);
    assert_eq!(get("NODE_ENV"), "production");
    // `provide` vide (non secrete) : jamais generee, creee vide comme avant
    // C9 (Compose distingue « vide » de « non definie »).
    assert_eq!(get("RESEND_API_KEY"), "");
    assert_eq!(get("SMTP_HOST"), "");
    // `default` sans valeur : rien n'est cree.
    assert!(vars.iter().all(|(k, _)| k != "LOG_LEVEL"), "{vars:?}");

    let generated = [&jwt, &pw, &instance, &session];
    // Jamais dans la reponse de creation…
    for v in generated {
        assert!(!r.raw.contains(v.as_str()));
    }
    // …ni dans la liste des variables (secrets, sans valeur)…
    let list = send(
        &state,
        &dev,
        "GET",
        &format!("/api/projects/{id}/variables"),
        None,
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.raw);
    for k in [
        "JWT_SECRET",
        "POSTGRES_PASSWORD",
        "INSTANCE_ID",
        "SESSION_SECRET",
    ] {
        let row = list
            .json()
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["key"] == k)
            .cloned()
            .unwrap();
        assert_eq!(row["secret"], true, "{k}");
        assert_eq!(row["value"], Value::Null, "{k}");
    }
    for v in generated {
        assert!(!list.raw.contains(v.as_str()));
    }
    // …ni dans l'audit, qui nomme les variables generees.
    let audit: Vec<String> =
        sqlx::query_scalar("SELECT detail::text FROM audit_events WHERE action = 'variable.bulk'")
            .fetch_all(&state.db)
            .await
            .unwrap();
    assert_eq!(audit.len(), 1, "{audit:?}");
    for v in generated {
        assert!(!audit[0].contains(v.as_str()), "{audit:?}");
    }
    let detail: Value = serde_json::from_str(&audit[0]).unwrap();
    assert_eq!(
        detail["generated"],
        json!([
            "JWT_SECRET",
            "POSTGRES_PASSWORD",
            "INSTANCE_ID",
            "SESSION_SECRET"
        ])
    );
    let confirmed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM build_arg_confirmations c JOIN environments e ON e.id = c.environment_id \
         WHERE e.project_id = $1::uuid AND c.arg = 'JWT_SECRET'",
    )
    .bind(&id)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(confirmed, 1);

    // Deux projets : deux tirages differents.
    let mut body = compose_project("app-b");
    body["variables"] = json!([
        { "key": "JWT_SECRET", "secret": true, "mode": "generate",
          "generate": { "kind": "hex", "length": 32 } }
    ]);
    let r = send(&state, &dev, "POST", "/api/projects", Some(body)).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let other = resolved(&state, r.json()["id"].as_str().unwrap()).await;
    assert_ne!(other[0].1, jwt);
}

/// C9 : le format demande est borne, le client n'envoie jamais de valeur
/// generee, et une cle d'un service externe n'est jamais generee.
#[tokio::test]
async fn generated_variables_are_validated() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let one = |key: &str, spec: Value| json!([{ "key": key, "secret": true, "mode": "generate", "generate": spec }]);
    for (why, variables) in [
        (
            "longueur trop courte",
            one("JWT_SECRET", json!({ "kind": "hex", "length": 8 })),
        ),
        (
            "longueur trop longue",
            one("JWT_SECRET", json!({ "kind": "base64", "length": 300 })),
        ),
        (
            "uuid de 32 octets",
            one("JWT_SECRET", json!({ "kind": "uuid", "length": 32 })),
        ),
        (
            "genre inconnu",
            one("JWT_SECRET", json!({ "kind": "base32", "length": 32 })),
        ),
        (
            "cle d'un service externe",
            one("RESEND_API_KEY", json!({ "kind": "hex", "length": 32 })),
        ),
        (
            "client OAuth",
            one(
                "GOOGLE_CLIENT_SECRET",
                json!({ "kind": "hex", "length": 32 }),
            ),
        ),
        (
            "sans format",
            json!([{ "key": "JWT_SECRET", "secret": true, "mode": "generate" }]),
        ),
        (
            "valeur envoyee par le client",
            json!([{ "key": "JWT_SECRET", "value": "xxxxxxxxxxxxxxxxxxxxxxxx", "secret": true,
                     "mode": "generate", "generate": { "kind": "hex", "length": 32 } }]),
        ),
        (
            "generee mais pas secrete",
            json!([{ "key": "JWT_SECRET", "secret": false, "mode": "generate",
                     "generate": { "kind": "hex", "length": 32 } }]),
        ),
        (
            "format sans generation",
            json!([{ "key": "JWT_SECRET", "value": "x", "secret": true, "mode": "provide",
                     "generate": { "kind": "hex", "length": 32 } }]),
        ),
        (
            "secret a fournir laisse vide",
            json!([{ "key": "STRIPE_SECRET_KEY", "value": "", "secret": true, "mode": "provide" }]),
        ),
    ] {
        let mut body = compose_project("refuse");
        body["variables"] = variables;
        let r = send(&state, &dev, "POST", "/api/projects", Some(body)).await;
        assert_eq!(r.status, 422, "{why} : {}", r.raw);
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM projects")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(n, 0);
    let vars: i64 = sqlx::query_scalar("SELECT count(*) FROM project_variables")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(vars, 0);
}

#[tokio::test]
async fn create_project_for_each_build_and_image_source() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;

    let docker = json!({
        "name": "api",
        "source": { "type": "git", "repository": "ciphera/api", "branch": "feat/charts" },
        "build": { "kind": "dockerfile", "path": "docker/Dockerfile" }
    });
    let r = send(&state, &dev, "POST", "/api/projects", Some(docker)).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.json()["build"]["path"], "docker/Dockerfile");

    let compose = json!({
        "name": "site",
        "source": { "type": "git", "repository": "ciphera/site", "branch": "main" },
        "build": { "kind": "compose", "path": "compose.yaml", "service": "web" }
    });
    let r = send(&state, &dev, "POST", "/api/projects", Some(compose)).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.json()["build"]["service"], "web");
    assert_eq!(r.json()["services"][0]["name"], "web");

    let image = json!({
        "name": "cache",
        "source": { "type": "image", "image": "ghcr.io/org/app:1.2" }
    });
    let r = send(&state, &dev, "POST", "/api/projects", Some(image)).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.json()["source"]["image"], "ghcr.io/org/app:1.2");
    assert!(r.json()["build"].is_null());
}

#[tokio::test]
async fn image_project_internal_ref_refused() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    for image in [
        "ciphera.invalid/web-production:1",
        "ciphera.invalid/staging/x:build",
        "ciphera/web-production:1",
        "ciphera-staging/x:build",
        "docker.io/ciphera/web-production:1",
        "index.docker.io/ciphera-staging/x:build",
        "registry-1.docker.io/ciphera/web",
        // Identifiant d'image (ou prefixe) au lieu d'un nom.
        "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "0123ab",
    ] {
        let body = json!({ "name": "cache", "source": { "type": "image", "image": image } });
        let r = send(&state, &dev, "POST", "/api/projects", Some(body)).await;
        assert_eq!(r.status, 422, "{image} : {}", r.raw);
        assert_eq!(r.code(), "validation_failed");
    }
    assert_eq!(
        send(&state, &dev, "GET", "/api/projects", None)
            .await
            .json(),
        json!([])
    );
}

#[tokio::test]
async fn project_name_rejects_injection() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let too_long = "a".repeat(64);
    for name in [
        "a;rm -rf /",
        "../x",
        "",
        "-a",
        "A",
        "a b",
        "a\n",
        too_long.as_str(),
        // Prefixe reserve aux conteneurs et reseaux de Ciphera.
        "ciphera",
        "ciphera-prepare",
    ] {
        let r = send(
            &state,
            &dev,
            "POST",
            "/api/projects",
            Some(git_project(name)),
        )
        .await;
        assert_eq!(r.status, 422, "nom {name:?} : {}", r.raw);
        assert_eq!(r.code(), "validation_failed");
    }
    // 63 caracteres : accepte.
    let ok = send(
        &state,
        &dev,
        "POST",
        "/api/projects",
        Some(git_project(&"a".repeat(63))),
    )
    .await;
    assert_eq!(ok.status, 201, "{}", ok.raw);
}

#[tokio::test]
async fn source_and_build_inputs_are_validated() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let git = |repository: &str, branch: &str, build: Value| json!({"name":"p","source":{"type":"git","repository":repository,"branch":branch},"build":build});
    let rp = || json!({"kind":"railpack"});
    let bad_bodies = [
        // depot : pas GitHub, pas https, caracteres interdits
        git("https://evil.example/o/r", "main", rp()),
        git("http://github.com/o/r", "main", rp()),
        git("o/r;id", "main", rp()),
        git("https://github.com/o/r/../x", "main", rp()),
        git("https://github.com/o/r?x=1", "main", rp()),
        // branche
        git("o/r", "main;id", rp()),
        git("o/r", "--upload-pack=x", rp()),
        git("o/r", "a..b", rp()),
        git("o/r", "a b", rp()),
        git("o/r", "", rp()),
        // chemins
        git(
            "o/r",
            "main",
            json!({"kind":"dockerfile","path":"../Dockerfile"}),
        ),
        git(
            "o/r",
            "main",
            json!({"kind":"dockerfile","path":"/etc/passwd"}),
        ),
        git("o/r", "main", json!({"kind":"dockerfile","path":"a b"})),
        git(
            "o/r",
            "main",
            json!({"kind":"compose","path":"c.yaml","service":"a;b"}),
        ),
        // image
        json!({"name":"p","source":{"type":"image","image":"nginx; rm -rf /"}}),
        json!({"name":"p","source":{"type":"image","image":"nginx $(id)"}}),
        json!({"name":"p","source":{"type":"image","image":"ng`id`inx"}}),
        json!({"name":"p","source":{"type":"image","image":""}}),
        // incoherences source / build
        json!({"name":"p","source":{"type":"git","repository":"o/r","branch":"main"}}),
        json!({"name":"p","source":{"type":"image","image":"nginx"},"build":{"kind":"railpack"}}),
        // champ inconnu
        json!({"name":"p","extra":1,"source":{"type":"image","image":"nginx"}}),
    ];
    for body in bad_bodies {
        let r = send(&state, &dev, "POST", "/api/projects", Some(body.clone())).await;
        assert_eq!(r.status, 422, "{body} : {}", r.raw);
    }
    assert_eq!(
        send(&state, &dev, "GET", "/api/projects", None)
            .await
            .json(),
        json!([])
    );
}

#[tokio::test]
async fn viewer_cannot_create_403() {
    let (state, _pg) = common::state().await;
    let viewer = login(&state, "viewer").await;
    let r = send(
        &state,
        &viewer,
        "POST",
        "/api/projects",
        Some(git_project("p")),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(r.code(), "forbidden");
    // Lecture permise.
    assert_eq!(
        send(&state, &viewer, "GET", "/api/projects", None)
            .await
            .status,
        200
    );
    // Sans session : 401.
    let r = call(&state, "GET", "/api/projects", Req::default()).await;
    assert_eq!(r.status, 401);
}

#[tokio::test]
async fn writes_require_csrf_token() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let r = call(
        &state,
        "POST",
        "/api/projects",
        Req {
            cookie: Some(&dev.0),
            body: Some(git_project("p")),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.raw);
}

#[tokio::test]
async fn delete_requires_admin() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let admin = login(&state, "admin").await;
    let created = send(
        &state,
        &dev,
        "POST",
        "/api/projects",
        Some(git_project("p")),
    )
    .await;
    let id = created.json()["id"].as_str().unwrap().to_string();
    let path = format!("/api/projects/{id}");

    let r = send(&state, &dev, "DELETE", &path, None).await;
    assert_eq!(r.status, 403, "{}", r.raw);
    assert_eq!(send(&state, &dev, "GET", &path, None).await.status, 200);

    let r = send(&state, &admin, "DELETE", &path, None).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    assert_eq!(send(&state, &admin, "GET", &path, None).await.status, 404);
    // Cascade : plus d'environnement, de service ni de source Git.
    for table in ["environments", "services", "git_sources"] {
        let n: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(n, 0, "{table}");
    }
    assert_eq!(
        send(&state, &admin, "DELETE", &path, None).await.status,
        404
    );
}

#[tokio::test]
async fn patch_updates_name_branch_and_build() {
    let (state, _pg) = common::state().await;
    let dev = login(&state, "developer").await;
    let viewer = login(&state, "viewer").await;
    let created = send(
        &state,
        &dev,
        "POST",
        "/api/projects",
        Some(git_project("p")),
    )
    .await;
    let id = created.json()["id"].as_str().unwrap().to_string();
    let path = format!("/api/projects/{id}");

    let r = send(
        &state,
        &dev,
        "PATCH",
        &path,
        Some(json!({"name":"renamed","branch":"develop","build":{"kind":"dockerfile","path":"Dockerfile"}})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let p = r.json();
    assert_eq!(p["name"], "renamed");
    assert_eq!(p["source"]["branch"], "develop");
    assert_eq!(p["build"]["kind"], "dockerfile");
    assert_eq!(p["services"][0]["name"], "renamed");

    for bad in [
        json!({"name":"a;b"}),
        json!({"branch":"x y"}),
        json!({"build":{"kind":"dockerfile","path":"../x"}}),
        json!({"role":"owner"}),
        json!({}),
    ] {
        let r = send(&state, &dev, "PATCH", &path, Some(bad.clone())).await;
        assert_eq!(r.status, 422, "{bad} : {}", r.raw);
    }
    assert_eq!(
        send(&state, &viewer, "PATCH", &path, Some(json!({"name":"x"})))
            .await
            .status,
        403
    );
    let missing = format!("/api/projects/{}", Uuid::new_v4());
    assert_eq!(
        send(&state, &dev, "PATCH", &missing, Some(json!({"name":"x"})))
            .await
            .status,
        404
    );
    assert_eq!(
        send(&state, &dev, "GET", "/api/projects/not-a-uuid", None)
            .await
            .status,
        404
    );
}
