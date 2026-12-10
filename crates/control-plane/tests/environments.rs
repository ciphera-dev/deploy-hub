//! Domaine `environments` (v0.2, tranche 2, tache 2) : creation d'un
//! environnement avec copie des reglages (services, variables publiques,
//! secrets seulement sur demande), branche unique, serveur placable,
//! placement paresseux sur le serveur local, et IP publiques des serveurs.
//! PostgreSQL requis (voir `common::database`).

mod common;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use api_types::projects::{Build, GitSource, ImageSource, Source};
use control_plane::agents::servers;
use control_plane::connectors::github::app::RepoLink;
use control_plane::domain::environments::{
    self as envs, EnvError, MAX_PER_PROJECT, NewEnvironment, ServerRefusal,
};
use control_plane::domain::projects::store;
use control_plane::domain::variables::Owner;
use control_plane::secrets::SecretBox;
use shared::config::Config;
use sqlx::PgPool;
use uuid::Uuid;

const SECRET: &str = "sk_test_ValeurJamaisRelue42";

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

async fn add_server(db: &PgPool, kind: &str) -> Uuid {
    let id = Uuid::new_v4();
    let role = if kind == "local" { "control" } else { "node" };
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

/// Projet Git (branche de production `main`) ou image, avec son
/// environnement `production` place sur `server` et un service `web`.
/// `healthcheck_path` reste vide : la contrainte de 0013 (`{0,1023}`)
/// depasse la limite de repetition des expressions de PostgreSQL (255) et
/// refuse toute valeur (signale a part).
async fn add_project(db: &PgPool, git: bool, server: Option<Uuid>) -> (Uuid, Uuid) {
    let id = Uuid::new_v4();
    let owner = add_user(db).await;
    sqlx::query(
        "INSERT INTO projects (id, name, source_kind, image_ref, build_kind, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(format!("app-{}", &id.simple().to_string()[..8]))
    .bind(if git { "git" } else { "image" })
    .bind((!git).then_some("nginx:1.27"))
    .bind(git.then_some("railpack"))
    .bind(owner)
    .execute(db)
    .await
    .unwrap();
    if git {
        sqlx::query(
            "INSERT INTO git_sources (project_id, repository, branch) VALUES ($1, 'acme/app', 'main')",
        )
        .bind(id)
        .execute(db)
        .await
        .unwrap();
    }
    let env = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO environments (id, project_id, name, server_id) VALUES ($1, $2, 'production', $3)",
    )
    .bind(env)
    .bind(id)
    .bind(server)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO services (id, environment_id, name, internal_port, healthcheck_path, \
                               run_as, read_only_rootfs) \
         VALUES ($1, $2, 'web', 8080, NULL, '1000:1000', true)",
    )
    .bind(Uuid::new_v4())
    .bind(env)
    .execute(db)
    .await
    .unwrap();
    (id, env)
}

async fn add_public(db: &PgPool, env: Uuid, key: &str, value: &str) {
    sqlx::query(
        "INSERT INTO project_variables (id, environment_id, key, secret, value, updated_at) \
         VALUES ($1, $2, $3, false, $4, now())",
    )
    .bind(Uuid::new_v4())
    .bind(env)
    .bind(key)
    .bind(value)
    .execute(db)
    .await
    .unwrap();
}

async fn add_secret(db: &PgPool, secrets: &SecretBox, env: Uuid, key: &str, value: &str) {
    let sealed = Owner::Project {
        environment: env,
        key,
    }
    .seal(secrets, value.as_bytes())
    .unwrap();
    sqlx::query(
        "INSERT INTO project_variables (id, environment_id, key, secret, value_sealed, updated_at) \
         VALUES ($1, $2, $3, true, $4, now())",
    )
    .bind(Uuid::new_v4())
    .bind(env)
    .bind(key)
    .bind(sealed)
    .execute(db)
    .await
    .unwrap();
}

fn new_env<'a>(
    name: &'a str,
    server: Uuid,
    branch: Option<&'a str>,
    actor: Uuid,
) -> NewEnvironment<'a> {
    NewEnvironment {
        name,
        server,
        branch,
        copy_from: None,
        copy_secrets: false,
        actor,
    }
}

async fn create(
    db: &PgPool,
    secrets: &SecretBox,
    project: Uuid,
    new: NewEnvironment<'_>,
) -> Result<envs::Created, EnvError> {
    let mut tx = db.begin().await.unwrap();
    let out = envs::create(&mut tx, secrets, project, new).await;
    if out.is_ok() {
        tx.commit().await.unwrap();
    }
    out
}

#[tokio::test]
async fn create_copies_services_and_public_variables() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let local = add_server(&db, "local").await;
    let remote = add_server(&db, "remote").await;
    let (project, prod) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    add_public(&db, prod, "API_URL", "https://api.example.test").await;
    add_public(&db, prod, "LOG_LEVEL", "info").await;
    // Service de production arrete : la marque n'est pas copiee.
    let deployment = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO deployments (id, project_id, environment_id, server_id, status, trigger, branch, \
                                  created_at) \
         VALUES ($1, $2, $3, $4, 'success', 'push', 'main', now())",
    )
    .bind(deployment)
    .bind(project)
    .bind(prod)
    .bind(local)
    .execute(&db)
    .await
    .unwrap();
    sqlx::query("UPDATE services SET stopped_deployment = $2 WHERE environment_id = $1")
        .bind(prod)
        .bind(deployment)
        .execute(&db)
        .await
        .unwrap();

    let created = create(
        &db,
        &secrets,
        project,
        new_env("staging", remote, Some("develop"), actor),
    )
    .await
    .unwrap();
    assert_eq!(created.copied_variables, 2);
    assert!(created.secrets_to_provide.is_empty());

    let (server, branch, moving, created_by): (
        Option<Uuid>,
        Option<String>,
        Option<Uuid>,
        Option<Uuid>,
    ) = sqlx::query_as(
        "SELECT server_id, branch, moving_from, created_by FROM environments WHERE id = $1",
    )
    .bind(created.id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(server, Some(remote));
    assert_eq!(branch.as_deref(), Some("develop"));
    assert_eq!(moving, None);
    assert_eq!(created_by, Some(actor));

    type Svc = (
        String,
        Option<i32>,
        Option<String>,
        Option<String>,
        bool,
        Option<Uuid>,
    );
    let services: Vec<Svc> = sqlx::query_as(
        "SELECT name, internal_port, healthcheck_path, run_as, read_only_rootfs, stopped_deployment \
         FROM services WHERE environment_id = $1",
    )
    .bind(created.id)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        services,
        vec![(
            "web".to_string(),
            Some(8080),
            None,
            Some("1000:1000".to_string()),
            true,
            None
        )]
    );
    let vars: Vec<(String, bool, Option<String>)> = sqlx::query_as(
        "SELECT key, secret, value FROM project_variables WHERE environment_id = $1 ORDER BY key",
    )
    .bind(created.id)
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        vars,
        vec![
            (
                "API_URL".to_string(),
                false,
                Some("https://api.example.test".to_string())
            ),
            ("LOG_LEVEL".to_string(), false, Some("info".to_string())),
        ]
    );

    // Lecture : liste, par nom, branche suivie.
    let mut conn = db.acquire().await.unwrap();
    let list = envs::list(&mut conn, project).await.unwrap();
    assert_eq!(
        list.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["production", "staging"]
    );
    let staging = envs::by_name(&mut conn, project, "staging")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(staging.id, created.id);
    assert_eq!(staging.project_id, project);
    assert_eq!(staging.server_id, Some(remote));
    assert_eq!(staging.branch.as_deref(), Some("develop"));
    assert_eq!(staging.moving_from, None);
    assert_eq!(staging.move_started_at, None);
    assert!(
        envs::by_name(&mut conn, project, "absent")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        envs::effective_branch(&mut conn, prod)
            .await
            .unwrap()
            .as_deref(),
        Some("main")
    );
    assert_eq!(
        envs::effective_branch(&mut conn, created.id)
            .await
            .unwrap()
            .as_deref(),
        Some("develop")
    );
}

#[tokio::test]
async fn secrets_are_not_copied_by_default() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let local = add_server(&db, "local").await;
    let (project, prod) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    add_public(&db, prod, "PUBLIC_URL", "https://example.test").await;
    add_secret(&db, &secrets, prod, "STRIPE_KEY", SECRET).await;
    add_secret(&db, &secrets, prod, "DATABASE_URL", SECRET).await;

    let created = create(
        &db,
        &secrets,
        project,
        new_env("staging", local, Some("develop"), actor),
    )
    .await
    .unwrap();
    assert_eq!(created.copied_variables, 1);
    assert_eq!(created.secrets_to_provide, ["DATABASE_URL", "STRIPE_KEY"]);
    let secret_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM project_variables WHERE environment_id = $1 AND secret",
    )
    .bind(created.id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(secret_rows, 0);
}

#[tokio::test]
async fn copied_secret_opens_only_with_its_new_owner() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let local = add_server(&db, "local").await;
    let (project, prod) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    add_secret(&db, &secrets, prod, "STRIPE_KEY", SECRET).await;

    let created = create(
        &db,
        &secrets,
        project,
        NewEnvironment {
            copy_secrets: true,
            ..new_env("staging", local, Some("develop"), actor)
        },
    )
    .await
    .unwrap();
    assert_eq!(created.copied_variables, 1);
    assert!(created.secrets_to_provide.is_empty());
    let (value, sealed): (Option<String>, Vec<u8>) = sqlx::query_as(
        "SELECT value, value_sealed FROM project_variables \
         WHERE environment_id = $1 AND key = 'STRIPE_KEY' AND secret",
    )
    .bind(created.id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(value, None);
    let original: Vec<u8> = sqlx::query_scalar(
        "SELECT value_sealed FROM project_variables WHERE environment_id = $1 AND key = 'STRIPE_KEY'",
    )
    .bind(prod)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_ne!(sealed, original, "rescelle, pas recopie");
    let owner = Owner::Project {
        environment: created.id,
        key: "STRIPE_KEY",
    };
    assert_eq!(
        owner.open(&secrets, &sealed).unwrap().as_slice(),
        SECRET.as_bytes()
    );
    let source = Owner::Project {
        environment: prod,
        key: "STRIPE_KEY",
    };
    assert!(source.open(&secrets, &sealed).is_err());
}

#[tokio::test]
async fn production_name_is_refused() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let local = add_server(&db, "local").await;
    let (project, _) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    let r = create(
        &db,
        &secrets,
        project,
        new_env("production", local, Some("develop"), actor),
    )
    .await;
    assert!(matches!(r, Err(EnvError::NameTaken)), "{r:?}");
    for bad in ["Staging", "-dev", "", "un nom"] {
        let r = create(
            &db,
            &secrets,
            project,
            new_env(bad, local, Some("dev"), actor),
        )
        .await;
        assert!(matches!(r, Err(EnvError::InvalidName)), "{bad} : {r:?}");
    }
    create(
        &db,
        &secrets,
        project,
        new_env("staging", local, Some("develop"), actor),
    )
    .await
    .unwrap();
    let r = create(
        &db,
        &secrets,
        project,
        new_env("staging", local, Some("autre"), actor),
    )
    .await;
    assert!(matches!(r, Err(EnvError::NameTaken)), "{r:?}");
    let r = create(
        &db,
        &secrets,
        Uuid::new_v4(),
        new_env("qa", local, Some("qa"), actor),
    )
    .await;
    assert!(matches!(r, Err(EnvError::NotFound)), "{r:?}");
}

#[tokio::test]
async fn eleventh_environment_is_refused() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let local = add_server(&db, "local").await;
    let (project, _) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    let branches: Vec<String> = (1..MAX_PER_PROJECT).map(|i| format!("b{i}")).collect();
    for (i, branch) in branches.iter().enumerate() {
        let name = format!("env-{i}");
        let mut tx = db.begin().await.unwrap();
        envs::create(
            &mut tx,
            &secrets,
            project,
            NewEnvironment {
                name: &name,
                server: local,
                branch: Some(branch.as_str()),
                copy_from: None,
                copy_secrets: false,
                actor,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM environments WHERE project_id = $1")
        .bind(project)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, MAX_PER_PROJECT);
    let r = create(
        &db,
        &secrets,
        project,
        new_env("onzieme", local, Some("b11"), actor),
    )
    .await;
    assert!(matches!(r, Err(EnvError::TooMany)), "{r:?}");
}

#[tokio::test]
async fn branch_used_by_production_is_refused() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let local = add_server(&db, "local").await;
    let (project, prod) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    let r = create(
        &db,
        &secrets,
        project,
        new_env("staging", local, Some("main"), actor),
    )
    .await;
    assert!(matches!(r, Err(EnvError::BranchInUse)), "{r:?}");
    // Projet Git : branche obligatoire et valide.
    let r = create(
        &db,
        &secrets,
        project,
        new_env("staging", local, None, actor),
    )
    .await;
    assert!(matches!(r, Err(EnvError::InvalidBranch)), "{r:?}");
    let r = create(
        &db,
        &secrets,
        project,
        new_env("staging", local, Some("-x"), actor),
    )
    .await;
    assert!(matches!(r, Err(EnvError::InvalidBranch)), "{r:?}");

    let staging = create(
        &db,
        &secrets,
        project,
        new_env("staging", local, Some("develop"), actor),
    )
    .await
    .unwrap();
    let r = create(
        &db,
        &secrets,
        project,
        new_env("qa", local, Some("develop"), actor),
    )
    .await;
    assert!(matches!(r, Err(EnvError::BranchInUse)), "{r:?}");

    // Changer de branche : memes regles ; production garde celle de sa source.
    let mut conn = db.acquire().await.unwrap();
    let r = envs::set_branch(&mut conn, staging.id, "main").await;
    assert!(matches!(r, Err(EnvError::BranchInUse)), "{r:?}");
    let r = envs::set_branch(&mut conn, staging.id, "a..b").await;
    assert!(matches!(r, Err(EnvError::InvalidBranch)), "{r:?}");
    let r = envs::set_branch(&mut conn, prod, "release").await;
    assert!(matches!(r, Err(EnvError::Production)), "{r:?}");
    let r = envs::set_branch(&mut conn, Uuid::new_v4(), "release").await;
    assert!(matches!(r, Err(EnvError::NotFound)), "{r:?}");
    envs::set_branch(&mut conn, staging.id, "release")
        .await
        .unwrap();
    assert_eq!(
        envs::effective_branch(&mut conn, staging.id)
            .await
            .unwrap()
            .as_deref(),
        Some("release")
    );
    drop(conn);
    // L'ancienne branche est liberee.
    create(
        &db,
        &secrets,
        project,
        new_env("qa", local, Some("develop"), actor),
    )
    .await
    .unwrap();

    // Projet image : jamais de branche.
    let (image, _) = add_project(&db, false, Some(local)).await;
    let r = create(
        &db,
        &secrets,
        image,
        new_env("staging", local, Some("develop"), actor),
    )
    .await;
    assert!(matches!(r, Err(EnvError::InvalidBranch)), "{r:?}");
    let created = create(&db, &secrets, image, new_env("staging", local, None, actor))
        .await
        .unwrap();
    let mut conn = db.acquire().await.unwrap();
    assert_eq!(
        envs::effective_branch(&mut conn, created.id).await.unwrap(),
        None
    );
    let r = envs::set_branch(&mut conn, created.id, "develop").await;
    assert!(matches!(r, Err(EnvError::InvalidBranch)), "{r:?}");
}

#[tokio::test]
async fn draining_or_revoked_server_is_refused() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let local = add_server(&db, "local").await;
    let draining = add_server(&db, "remote").await;
    let revoked = add_server(&db, "remote").await;
    sqlx::query("UPDATE servers SET draining_at = now() WHERE id = $1")
        .bind(draining)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(revoked)
        .execute(&db)
        .await
        .unwrap();
    let (project, _) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    let mut conn = db.acquire().await.unwrap();
    assert_eq!(
        envs::check_placeable(&mut conn, local).await.unwrap(),
        Ok(())
    );
    assert_eq!(
        envs::check_placeable(&mut conn, draining).await.unwrap(),
        Err(ServerRefusal::Draining)
    );
    assert_eq!(
        envs::check_placeable(&mut conn, revoked).await.unwrap(),
        Err(ServerRefusal::Revoked)
    );
    assert_eq!(
        envs::check_placeable(&mut conn, Uuid::new_v4())
            .await
            .unwrap(),
        Err(ServerRefusal::Unknown)
    );
    drop(conn);
    for (server, refusal) in [
        (draining, ServerRefusal::Draining),
        (revoked, ServerRefusal::Revoked),
        (Uuid::new_v4(), ServerRefusal::Unknown),
    ] {
        let r = create(
            &db,
            &secrets,
            project,
            new_env("staging", server, Some("develop"), actor),
        )
        .await;
        assert!(
            matches!(r, Err(EnvError::Server(got)) if got == refusal),
            "{refusal:?} : {r:?}"
        );
    }
}

#[tokio::test]
async fn build_arg_confirmations_are_not_copied() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let local = add_server(&db, "local").await;
    let (project, prod) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    add_public(&db, prod, "NPM_TOKEN", "public").await;
    sqlx::query(
        "INSERT INTO build_arg_confirmations (environment_id, arg, variable, confirmed_by, confirmed_at) \
         VALUES ($1, 'NPM_TOKEN', 'NPM_TOKEN', $2, now())",
    )
    .bind(prod)
    .bind(actor)
    .execute(&db)
    .await
    .unwrap();
    let created = create(
        &db,
        &secrets,
        project,
        new_env("staging", local, Some("develop"), actor),
    )
    .await
    .unwrap();
    let copied: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM build_arg_confirmations WHERE environment_id = $1",
    )
    .bind(created.id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(copied, 0);
}

/// Copie depuis un autre environnement que la production ; un
/// environnement d'un autre projet est introuvable.
#[tokio::test]
async fn copy_from_another_environment() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let local = add_server(&db, "local").await;
    let (project, _) = add_project(&db, true, Some(local)).await;
    let (_, foreign) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    let staging = create(
        &db,
        &secrets,
        project,
        new_env("staging", local, Some("develop"), actor),
    )
    .await
    .unwrap();
    add_public(&db, staging.id, "ONLY_STAGING", "1").await;
    let qa = create(
        &db,
        &secrets,
        project,
        NewEnvironment {
            copy_from: Some(staging.id),
            ..new_env("qa", local, Some("qa"), actor)
        },
    )
    .await
    .unwrap();
    assert_eq!(qa.copied_variables, 1);
    let r = create(
        &db,
        &secrets,
        project,
        NewEnvironment {
            copy_from: Some(foreign),
            ..new_env("demo", local, Some("demo"), actor)
        },
    )
    .await;
    assert!(matches!(r, Err(EnvError::NotFound)), "{r:?}");
}

#[tokio::test]
async fn null_server_is_lazily_set_to_local() {
    let (db, _pg) = common::database().await;
    let remote = add_server(&db, "remote").await;
    // Aucun serveur local : rien a placer, la ligne reste vide.
    let (project, unplaced) = add_project(&db, true, None).await;
    let mut conn = db.acquire().await.unwrap();
    // Liste : l'environnement sans serveur reste visible (il compte dans le
    // plafond), sans serveur.
    let listed = envs::list(&mut conn, project).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].id, listed[0].server_id), (unplaced, None));
    assert_eq!(
        envs::by_name(&mut conn, project, "production")
            .await
            .unwrap()
            .map(|e| e.server_id),
        Some(None)
    );
    assert_eq!(
        envs::placed_server(&mut conn, unplaced).await.unwrap(),
        None
    );
    drop(conn);
    let local = add_server(&db, "local").await;
    let mut conn = db.acquire().await.unwrap();
    assert_eq!(
        envs::placed_server(&mut conn, unplaced).await.unwrap(),
        Some(local)
    );
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT server_id FROM environments WHERE id = $1")
            .bind(unplaced)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    assert_eq!(stored, Some(local));
    // Deja place : inchange.
    let (_, placed) = add_project(&db, true, Some(remote)).await;
    assert_eq!(
        envs::placed_server(&mut conn, placed).await.unwrap(),
        Some(remote)
    );
    assert_eq!(
        envs::placed_server(&mut conn, Uuid::new_v4())
            .await
            .unwrap(),
        None
    );
}

/// Un projet cree apres la migration a sa production placee : serveur
/// local, comme les deploiements de la v0.1.
#[tokio::test]
async fn new_project_production_is_placed() {
    let (db, _pg) = common::database().await;
    let _remote = add_server(&db, "remote").await;
    let local = add_server(&db, "local").await;
    let actor = add_user(&db).await;
    let mut tx = db.begin().await.unwrap();
    let project = store::create(
        &mut tx,
        &store::Draft {
            name: "boutique".into(),
            source: Source::Git(GitSource {
                repository: "acme/boutique".into(),
                branch: "main".into(),
            }),
            build: Some(Build::Railpack),
        },
        actor,
        RepoLink {
            via_app: false,
            repo_id: None,
        },
        None,
    )
    .await
    .unwrap();
    let image = store::create(
        &mut tx,
        &store::Draft {
            name: "vitrine".into(),
            source: Source::Image(ImageSource {
                image: "nginx:1.27".into(),
            }),
            build: None,
        },
        actor,
        RepoLink {
            via_app: false,
            repo_id: None,
        },
        None,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    for p in [project, image] {
        let (server, branch): (Option<Uuid>, Option<String>) = sqlx::query_as(
            "SELECT server_id, branch FROM environments WHERE project_id = $1 AND name = 'production'",
        )
        .bind(p)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(server, Some(local));
        assert_eq!(branch, None);
    }
}

fn config(vars: &[(&str, &str)]) -> Arc<Config> {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Arc::new(
        Config::from_lookup(|name| {
            if name == "CIPHERA_DATABASE_URL" {
                return Some("postgres://u:p@127.0.0.1/c".to_string());
            }
            vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        })
        .unwrap(),
    )
}

#[tokio::test]
async fn public_ips_follow_config_for_local() {
    let (db, _pg) = common::database().await;
    let local = add_server(&db, "local").await;
    let remote = add_server(&db, "remote").await;
    let cfg = config(&[
        ("CIPHERA_PUBLIC_IP", "203.0.113.7"),
        ("CIPHERA_PUBLIC_IP6", "2001:db8::7"),
    ]);
    servers::sync_local_public_ips(&db, &cfg).await.unwrap();
    let mut conn = db.acquire().await.unwrap();
    assert_eq!(
        servers::public_ips(&mut conn, local).await.unwrap(),
        (
            Some(Ipv4Addr::new(203, 0, 113, 7)),
            Some("2001:db8::7".parse::<Ipv6Addr>().unwrap())
        )
    );
    assert_eq!(
        servers::public_ips(&mut conn, remote).await.unwrap(),
        (None, None)
    );
    assert_eq!(
        servers::public_ips(&mut conn, Uuid::new_v4())
            .await
            .unwrap(),
        (None, None)
    );
    drop(conn);
    // Configuration changee : la base suit, y compris l'absence d'adresse.
    servers::sync_local_public_ips(&db, &config(&[("CIPHERA_PUBLIC_IP", "198.51.100.9")]))
        .await
        .unwrap();
    let mut conn = db.acquire().await.unwrap();
    assert_eq!(
        servers::public_ips(&mut conn, local).await.unwrap(),
        (Some(Ipv4Addr::new(198, 51, 100, 9)), None)
    );
    drop(conn);
    servers::sync_local_public_ips(&db, &config(&[]))
        .await
        .unwrap();
    let mut conn = db.acquire().await.unwrap();
    assert_eq!(
        servers::public_ips(&mut conn, local).await.unwrap(),
        (None, None)
    );
}

#[test]
fn suggested_public_ip_ignores_private_and_cgnat() {
    for private in [
        "10.0.0.1",
        "100.64.0.1",
        "192.168.1.1",
        "172.16.0.1",
        "127.0.0.1",
        "169.254.1.1",
        "0.0.0.0",
        "255.255.255.255",
        "224.0.0.1",
        "fd00::1",
        "fe80::1",
        "::1",
        "::",
        "ff02::1",
        "::ffff:10.0.0.1",
        // Bancs d'essai 2001:2::/48, ORCHID 2001:10::/28 et ORCHIDv2
        // 2001:20::/28 : jamais l'adresse d'un hote joignable.
        "2001:2::1",
        "2001:2:0:ffff::1",
        "2001:10::1",
        "2001:1f:ffff::1",
        "2001:20::1",
        "2001:2f:ffff::1",
    ] {
        let ip: IpAddr = private.parse().unwrap();
        assert_eq!(servers::suggested_public_ip(ip), None, "{private}");
    }
    let public: IpAddr = "203.0.113.7".parse().unwrap();
    assert_eq!(servers::suggested_public_ip(public), Some(public));
    let v6: IpAddr = "2a01:4f8::1".parse().unwrap();
    assert_eq!(servers::suggested_public_ip(v6), Some(v6));
    // Voisines des plages refusees, et documentation (choix P08) : admises.
    for public in ["2001:2:1::1", "2001:30::1", "2001:4860::1", "2001:db8::1"] {
        let ip: IpAddr = public.parse().unwrap();
        assert_eq!(servers::suggested_public_ip(ip), Some(ip), "{public}");
    }
    // IPv4 vue en `::ffff:a.b.c.d` (ecoute sur `::`) : forme canonique.
    let mapped: IpAddr = "::ffff:203.0.113.7".parse().unwrap();
    assert_eq!(servers::suggested_public_ip(mapped), Some(public));
}

/// Precision P02 : adresses de transition 6to4 (`2002::/16`) et Teredo
/// (`2001::/32`) refusees ; elles portent une autre adresse IPv4 et ne sont
/// jamais l'adresse stable d'un serveur. Les plages de documentation
/// (RFC 5737, RFC 3849) restent admises : elles ne sont jamais routees,
/// une verification DNS qui les vise echoue d'elle-meme.
#[test]
fn transition_addresses_are_not_public() {
    for transition in ["2002:cb00:7107::1", "2001:0:4136:e378::1", "2001::1"] {
        let ip: IpAddr = transition.parse().unwrap();
        assert_eq!(servers::suggested_public_ip(ip), None, "{transition}");
    }
    for documentation in ["192.0.2.10", "198.51.100.9", "203.0.113.7", "2001:db8::7"] {
        let ip: IpAddr = documentation.parse().unwrap();
        assert_eq!(
            servers::suggested_public_ip(ip),
            Some(ip),
            "{documentation}"
        );
    }
}

/// Precision P02 : une erreur de base de donnees n'est plus rendue comme
/// un serveur inconnu.
#[tokio::test]
async fn check_placeable_reports_database_errors() {
    let (db, _pg) = common::database().await;
    let mut tx = db.begin().await.unwrap();
    // Transaction annulee par une erreur : toute requete suivante echoue.
    assert!(sqlx::query("SELECT 1/0").execute(&mut *tx).await.is_err());
    assert!(
        envs::check_placeable(&mut tx, Uuid::new_v4())
            .await
            .is_err()
    );
}

/// Deux creations simultanees sur la dixieme place : le verrou du projet
/// les sert l'une apres l'autre, une seule passe.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creations_cannot_exceed_the_cap() {
    let (db, _pg) = common::database().await;
    let secrets = std::sync::Arc::new(secret_box());
    let local = add_server(&db, "local").await;
    let (project, _) = add_project(&db, true, Some(local)).await;
    let actor = add_user(&db).await;
    for i in 1..MAX_PER_PROJECT - 1 {
        let (name, branch) = (format!("env-{i}"), format!("b{i}"));
        create(
            &db,
            &secrets,
            project,
            new_env(&name, local, Some(&branch), actor),
        )
        .await
        .unwrap();
    }
    let attempt = |name: &'static str| {
        let (db, secrets) = (db.clone(), secrets.clone());
        tokio::spawn(async move {
            let mut tx = db.begin().await.unwrap();
            let r = envs::create(
                &mut tx,
                &secrets,
                project,
                new_env(name, local, Some(name), actor),
            )
            .await;
            if r.is_ok() {
                // Fenetre elargie : l'autre creation attend le verrou.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                tx.commit().await.unwrap();
            }
            r.map(|_| ())
        })
    };
    let (a, b) = tokio::join!(attempt("dixieme-a"), attempt("dixieme-b"));
    let results = [a.unwrap(), b.unwrap()];
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    assert!(
        results.iter().any(|r| matches!(r, Err(EnvError::TooMany))),
        "{results:?}"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM environments WHERE project_id = $1")
        .bind(project)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, MAX_PER_PROJECT);
}

/// Serveur de la production d'un nouveau projet : verrouille en partage
/// jusqu'a la fin de la transaction, une revocation concurrente attend.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_server_is_locked_until_the_project_is_created() {
    let (db, _pg) = common::database().await;
    let remote = add_server(&db, "remote").await;
    let mut tx = db.begin().await.unwrap();
    assert_eq!(envs::default_server(&mut tx).await.unwrap(), Some(remote));
    let revoke = {
        let db = db.clone();
        tokio::spawn(async move {
            sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
                .bind(remote)
                .execute(&db)
                .await
                .unwrap();
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!revoke.is_finished(), "la revocation n'a pas attendu");
    tx.commit().await.unwrap();
    revoke.await.unwrap();
    // Revoque : plus jamais choisi.
    let mut conn = db.acquire().await.unwrap();
    assert_eq!(envs::default_server(&mut conn).await.unwrap(), None);
}

/// Precision P05 : le projet Compose d'un environnement sur un noeud ne
/// garde que les 8 premiers caracteres de son identifiant. Un tirage dont
/// le debut est deja pris dans le projet est refait.
#[tokio::test]
async fn create_draws_again_when_the_compose_prefix_is_taken() {
    let (db, _pg) = common::database().await;
    let secrets = secret_box();
    let remote = add_server(&db, "remote").await;
    let (project, prod) = add_project(&db, true, Some(remote)).await;
    let actor = add_user(&db).await;
    // Meme debut que production, fin differente.
    let mut clash = *prod.as_bytes();
    clash[15] ^= 0xff;
    let clash = Uuid::from_bytes(clash);
    assert_eq!(
        &clash.simple().to_string()[..8],
        &prod.simple().to_string()[..8]
    );
    let free = Uuid::new_v4();
    let mut draws = vec![free, clash];
    let mut tx = db.begin().await.unwrap();
    let created = envs::create_with(
        &mut tx,
        &secrets,
        project,
        new_env("staging", remote, Some("develop"), actor),
        || draws.pop().expect("deux tirages au plus"),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(created.id, free);
}
