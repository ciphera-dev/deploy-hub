//! Matrice d'autorisation : chaque endpoint de `api_types::openapi()` (et
//! chaque route du routeur absente du document) est appele sans session et
//! avec chaque role, et le statut est compare a `authz::allowed`.
//!
//! Lecture des resultats :
//! - « sans session » : cookie de session forge et jeton CSRF qui lui
//!   correspond (la couche CSRF laisse passer : c'est bien l'extracteur de
//!   session qui doit repondre 401 `unauthenticated`) ;
//! - role refuse : 403 `forbidden` ;
//! - role autorise : ni 401 ni 403. Les identifiants des chemins n'existent
//!   pas et les corps sont vides : l'appel atteint le gestionnaire, qui
//!   repond 2xx, 400, 404, 409, 415 ou 422 selon le cas, sans effet de bord
//!   notable.
//!
//! Un endpoint ajoute a `openapi()` sans ligne dans `MATRIX` fait echouer
//! `matrix_covers_openapi_exactly`.

mod common;

use std::collections::BTreeSet;

use common::api::{Req, call};
use control_plane::auth::{csrf, password};
use control_plane::authz::{self, Level, Resource, Role};
use control_plane::state::AppState;
use serde_json::json;
use uuid::Uuid;

const PASSWORD: &str = "correct horse battery staple";
const HOST: &str = "panel.example";
const ORIGIN: &str = "https://panel.example";

const ROLES: [Role; 5] = [
    Role::Owner,
    Role::Admin,
    Role::Ops,
    Role::Developer,
    Role::Viewer,
];

/// Garde attendue d'un endpoint.
#[derive(Clone, Copy, Debug)]
enum Guard {
    /// Sans session, par conception (raison donnee).
    Public(&'static str),
    /// Session complete, quel que soit le role (compte connecte lui-meme).
    Session,
    /// `Require<R, L>` : `authz::allowed(role, R, L)`.
    Role(Resource, Level),
    /// `Require<Settings, Admin>` puis `owner_only` : proprietaire seulement.
    Owner,
    /// Lien d'une base (D1) : `Require<Databases, Write>` puis `Variables`,
    /// `Write` (sinon `403 link_forbidden`).
    Link,
}

use Guard::{Link, Owner, Public, Role as R, Session};
use Level::{Admin as A, Read as Rd, Write as W};
use Resource::*;

const SETUP: Guard = Public("assistant d'installation : jeton X-Setup-Token, avant tout compte");
const AUTH: Guard = Public("connexion, MFA, inscription, invitation, mot de passe oublie");

/// Endpoints de `openapi()`.
const MATRIX: &[(&str, &str, Guard)] = &[
    ("GET", "/api/health", Public("sonde de sante, sans donnee")),
    ("GET", "/api/setup/status", SETUP),
    ("POST", "/api/setup/checks", SETUP),
    ("POST", "/api/setup/complete", SETUP),
    ("POST", "/api/auth/login", AUTH),
    ("POST", "/api/auth/logout", AUTH),
    ("GET", "/api/auth/mfa/methods", AUTH),
    ("POST", "/api/auth/mfa/verify", AUTH),
    ("POST", "/api/auth/recovery-code", AUTH),
    ("GET", "/api/auth/webauthn/status", AUTH),
    ("POST", "/api/auth/webauthn/assert/options", AUTH),
    ("POST", "/api/auth/webauthn/assert/verify", AUTH),
    ("GET", "/api/auth/invitations/{token}", AUTH),
    ("POST", "/api/auth/invitations/{token}/accept", AUTH),
    ("GET", "/api/auth/register", AUTH),
    ("POST", "/api/auth/register", AUTH),
    ("GET", "/api/auth/password/forgot", AUTH),
    ("POST", "/api/auth/password/forgot", AUTH),
    ("GET", "/api/auth/password/reset/{token}", AUTH),
    ("POST", "/api/auth/password/reset", AUTH),
    ("GET", "/api/auth/email-verification/{token}", AUTH),
    ("POST", "/api/auth/email-verification/{token}/confirm", AUTH),
    (
        "POST",
        "/v1/hooks/deploy/{hookId}",
        Public("deploy hook : jeton dh_ dans l'URL, compare a temps constant"),
    ),
    (
        "POST",
        "/v1/webhooks/github",
        Public("webhook GitHub : signature HMAC-SHA256 X-Hub-Signature-256"),
    ),
    (
        "POST",
        "/v1/agents/enroll",
        Public(
            "enrôlement d'un agent par jeton : appel d'une machine sans session (hors CSRF), \
             depuis un serveur distant que la liste d'IP du panneau ne connait pas (exempte) ; \
             jeton cj_ a usage unique compare par hache, lie a la cle de la CSR, 10 appels \
             par minute et par IP",
        ),
    ),
    ("GET", "/api/ws/logs", R(Logs, Rd)),
    ("GET", "/api/deployments/{id}/logs.txt", R(Logs, Rd)),
    // Compte connecte.
    ("GET", "/api/me", Session),
    ("PATCH", "/api/me", Session),
    ("GET", "/api/me/avatar", Session),
    ("PUT", "/api/me/avatar", Session),
    ("DELETE", "/api/me/avatar", Session),
    ("POST", "/api/me/password", Session),
    ("GET", "/api/me/sessions", Session),
    ("DELETE", "/api/me/sessions/{id}", Session),
    ("GET", "/api/me/notification-prefs", Session),
    ("PUT", "/api/me/notification-prefs", Session),
    ("POST", "/api/me/mfa/totp/start", Session),
    ("POST", "/api/me/mfa/totp/confirm", Session),
    ("DELETE", "/api/me/mfa/totp", Session),
    ("GET", "/api/me/webauthn", Session),
    ("POST", "/api/me/webauthn/register/options", Session),
    ("POST", "/api/me/webauthn/register/verify", Session),
    ("DELETE", "/api/me/webauthn/{id}", Session),
    // Equipe.
    ("GET", "/api/team/members", R(Team, A)),
    ("PATCH", "/api/team/members/{id}", R(Team, A)),
    ("DELETE", "/api/team/members/{id}", R(Team, A)),
    ("GET", "/api/team/invitations", R(Team, A)),
    ("POST", "/api/team/invitations", R(Team, A)),
    ("DELETE", "/api/team/invitations/{id}", R(Team, A)),
    ("POST", "/api/team/members/{id}/reset-link", R(Team, A)),
    ("POST", "/api/team/members/{id}/reset-mfa", R(Team, A)),
    // Projets.
    ("GET", "/api/overview", R(Projects, Rd)),
    ("GET", "/api/metrics", R(Servers, Rd)),
    ("GET", "/api/ws/metrics", R(Servers, Rd)),
    ("GET", "/api/servers", R(Servers, Rd)),
    ("GET", "/api/servers/{id}", R(Servers, Rd)),
    ("PATCH", "/api/servers/{id}", R(Servers, A)),
    // Actions serveur : `reset_root_password` reserve en plus au
    // proprietaire par le gestionnaire (tests/server_ops.rs).
    ("POST", "/api/servers/{id}/ops", R(Servers, A)),
    ("GET", "/api/servers/{id}/ops", R(Servers, Rd)),
    ("GET", "/api/servers/{id}/ops/{opId}", R(Servers, Rd)),
    ("GET", "/api/servers/{id}/environments", R(Servers, Rd)),
    // Cles SSH de l'instance ; suppression avec confirmation renforcee.
    ("GET", "/api/ssh-keys", R(Servers, Rd)),
    ("POST", "/api/ssh-keys", R(Servers, A)),
    ("DELETE", "/api/ssh-keys/{id}", R(Servers, A)),
    ("GET", "/api/projects", R(Projects, Rd)),
    ("POST", "/api/projects", R(Projects, W)),
    ("GET", "/api/projects/{id}", R(Projects, Rd)),
    ("PATCH", "/api/projects/{id}", R(Projects, W)),
    ("DELETE", "/api/projects/{id}", R(Projects, A)),
    ("GET", "/api/projects/{id}/environments", R(Projects, Rd)),
    ("POST", "/api/projects/{id}/environments", R(Projects, W)),
    (
        "PATCH",
        "/api/projects/{id}/environments/{env}",
        R(Projects, W),
    ),
    // Deplacer et supprimer : administration des projets et confirmation
    // renforcee (D5).
    (
        "DELETE",
        "/api/projects/{id}/environments/{env}",
        R(Projects, A),
    ),
    (
        "POST",
        "/api/projects/{id}/environments/{env}/move",
        R(Projects, A),
    ),
    (
        "DELETE",
        "/api/projects/{id}/environments/{env}/move",
        R(Projects, A),
    ),
    // Etat d'un deplacement (bandeau du panneau) : lecture.
    (
        "GET",
        "/api/projects/{id}/environments/{env}/move",
        R(Projects, Rd),
    ),
    (
        "POST",
        "/api/projects/{id}/environments/{env}/move/finish",
        R(Projects, A),
    ),
    ("GET", "/api/projects/{id}/git", R(Projects, Rd)),
    ("PATCH", "/api/projects/{id}/git", R(Projects, W)),
    ("GET", "/api/projects/{id}/deploy-hooks", R(Projects, A)),
    ("POST", "/api/projects/{id}/deploy-hooks", R(Projects, A)),
    (
        "PATCH",
        "/api/projects/{id}/deploy-hooks/{hookId}",
        R(Projects, A),
    ),
    (
        "DELETE",
        "/api/projects/{id}/deploy-hooks/{hookId}",
        R(Projects, A),
    ),
    ("GET", "/api/projects/{id}/overview", R(Projects, Rd)),
    ("GET", "/api/projects/{id}/services", R(Projects, Rd)),
    ("PATCH", "/api/projects/{id}/services/{sid}", R(Projects, W)),
    ("GET", "/api/git/providers/github/repos", R(Projects, W)),
    ("GET", "/api/git/providers/github/branches", R(Projects, W)),
    (
        "GET",
        "/api/git/providers/github/compose-files",
        R(Projects, W),
    ),
    (
        "GET",
        "/api/git/providers/github/compose-services",
        R(Projects, W),
    ),
    (
        "GET",
        "/api/git/providers/github/compose-analysis",
        R(Projects, W),
    ),
    (
        "GET",
        "/api/git/providers/github/env-analysis",
        R(Projects, W),
    ),
    // Deploiements.
    ("POST", "/api/projects/{id}/deployments", R(Deployments, W)),
    ("POST", "/api/projects/{id}/restart", R(Deployments, W)),
    ("POST", "/api/projects/{id}/redeploy", R(Deployments, W)),
    (
        "POST",
        "/api/projects/{id}/services/{sid}/restart",
        R(Deployments, W),
    ),
    (
        "POST",
        "/api/projects/{id}/services/{sid}/stop",
        R(Deployments, W),
    ),
    ("GET", "/api/deployments", R(Deployments, Rd)),
    ("GET", "/api/deployments/{id}", R(Deployments, Rd)),
    ("POST", "/api/deployments/{id}/cancel", R(Deployments, W)),
    ("POST", "/api/deployments/{id}/rollback", R(Deployments, W)),
    // Variables.
    ("GET", "/api/projects/{id}/variables", R(Variables, Rd)),
    ("PUT", "/api/projects/{id}/variables", R(Variables, W)),
    ("PUT", "/api/projects/{id}/variables/bulk", R(Variables, W)),
    (
        "GET",
        "/api/projects/{id}/variables/status",
        R(Variables, Rd),
    ),
    (
        "GET",
        "/api/projects/{id}/variables/globals",
        R(Variables, Rd),
    ),
    (
        "DELETE",
        "/api/projects/{id}/variables/{key}",
        R(Variables, W),
    ),
    ("GET", "/api/projects/{id}/build-args", R(Variables, Rd)),
    (
        "PUT",
        "/api/projects/{id}/build-args/{arg}/{variable}",
        R(Variables, W),
    ),
    (
        "DELETE",
        "/api/projects/{id}/build-args/{arg}/{variable}",
        R(Variables, W),
    ),
    ("GET", "/api/variables", R(Variables, A)),
    ("POST", "/api/variables", R(Variables, A)),
    ("GET", "/api/variables/export", R(Variables, A)),
    ("PATCH", "/api/variables/{id}", R(Variables, A)),
    ("DELETE", "/api/variables/{id}", R(Variables, A)),
    // Bases de donnees (D1) ; suppression avec confirmation renforcee.
    ("GET", "/api/databases", R(Databases, Rd)),
    ("GET", "/api/databases/engines", R(Databases, Rd)),
    ("GET", "/api/databases/{id}", R(Databases, Rd)),
    ("POST", "/api/databases", R(Databases, W)),
    ("PATCH", "/api/databases/{id}", R(Databases, W)),
    ("POST", "/api/databases/{id}/restart", R(Databases, W)),
    ("POST", "/api/databases/{id}/ops/retry", R(Databases, W)),
    ("POST", "/api/databases/{id}/update", R(Databases, W)),
    ("DELETE", "/api/databases/{id}", R(Databases, A)),
    // Identifiants (confirmation renforcee), rotation et replicas (D1).
    ("POST", "/api/databases/{id}/credentials", R(Databases, W)),
    ("POST", "/api/databases/{id}/rotate", R(Databases, W)),
    ("PUT", "/api/databases/{id}/replicas", R(Databases, W)),
    // Lien a un environnement : `Variables` ecriture en plus, verifie par
    // la route (`403 link_forbidden`, tests croises de databases_api).
    ("PUT", "/api/databases/{id}/link", Link),
    ("DELETE", "/api/databases/{id}/link", Link),
    // Domaines.
    ("GET", "/api/domains", R(Domains, Rd)),
    ("POST", "/api/domains", R(Domains, W)),
    ("PATCH", "/api/domains", R(Domains, W)),
    ("PATCH", "/api/domains/{id}", R(Domains, W)),
    ("DELETE", "/api/domains/{id}", R(Domains, W)),
    ("POST", "/api/domains/{id}/verify", R(Domains, W)),
    ("POST", "/api/domains/{id}/renew", R(Domains, W)),
    ("POST", "/api/domains/{id}/primary", R(Domains, W)),
    ("POST", "/api/domains/{id}/redirect", R(Domains, W)),
    // Parametres de l'instance.
    ("GET", "/api/settings/general", R(Settings, A)),
    ("PATCH", "/api/settings/general", R(Settings, A)),
    ("GET", "/api/settings/deployments", R(Settings, A)),
    ("PATCH", "/api/settings/deployments", R(Settings, A)),
    ("GET", "/api/settings/security", R(Settings, A)),
    ("PATCH", "/api/settings/security", R(Settings, A)),
    ("GET", "/api/settings/notifications", R(Settings, A)),
    ("PUT", "/api/settings/notifications", Owner),
    ("GET", "/api/connectors/github", R(Settings, A)),
    ("DELETE", "/api/connectors/github", R(Settings, A)),
    ("POST", "/api/connectors/github/manifest", R(Settings, A)),
    ("GET", "/api/connectors/github/callback", R(Settings, A)),
    ("GET", "/api/system/version", R(Settings, A)),
    ("GET", "/api/system/update-status", R(Settings, A)),
    // Espace (en-tete, menu « Espaces ») : lecture par tout membre,
    // modification comme Parametres › General.
    ("GET", "/api/workspace", Session),
    ("PATCH", "/api/workspace", R(Settings, A)),
    ("GET", "/api/workspace/avatar", Session),
    ("PUT", "/api/workspace/avatar", R(Settings, A)),
    ("DELETE", "/api/workspace/avatar", R(Settings, A)),
    // Proprietaire seulement.
    ("GET", "/api/settings/danger", Owner),
    ("GET", "/api/settings/panel-domain", Owner),
    ("PUT", "/api/settings/panel-domain", Owner),
    ("POST", "/api/settings/panel-domain/confirm", Owner),
    ("POST", "/api/settings/panel-domain/recheck", Owner),
    ("DELETE", "/api/settings/panel-domain", Owner),
    ("PUT", "/api/settings/panel-domain/hsts", Owner),
    ("POST", "/api/organization/export", Owner),
    ("DELETE", "/api/organization", Owner),
    ("POST", "/api/system/update", Owner),
    ("POST", "/api/servers/join-tokens", Owner),
    ("GET", "/api/servers/join-tokens/{id}", Owner),
    // Revocation : proprietaire, confirmation renforcee.
    ("DELETE", "/api/servers/{id}", Owner),
    // Depot des cles SSH sur un serveur : proprietaire, confirmation
    // renforcee.
    ("PUT", "/api/servers/{id}/ssh-keys", Owner),
];

/// Routes du routeur absentes de `openapi()` : aucune depuis que le flux de
/// logs, le telechargement et le webhook y figurent. Liste complete :
/// controlee par `every_router_route_is_in_the_matrix` (routes lues dans
/// `src/`).
const OUTSIDE_OPENAPI: &[(&str, &str, Guard)] = &[];

/// Sans session par conception, mais hors du plan de controle : rien a
/// appeler ici, liste pour qu'aucune exemption ne reste implicite
/// (`control_plane_does_not_serve_acme_challenges` : 404 ici).
#[allow(dead_code)]
const EXEMPT_ELSEWHERE: &[(&str, &str)] = &[(
    "/.well-known/acme-challenge/{token}",
    "defi ACME http-01 servi par le proxy (crates/proxy), jeton public par nature",
)];

/// Seuls chemins `/api/*` admis sans session.
fn session_free_api_path(path: &str) -> bool {
    path == "/api/health" || path.starts_with("/api/setup/") || path.starts_with("/api/auth/")
}

fn documented() -> BTreeSet<(String, String)> {
    let doc = serde_json::to_value(api_types::openapi()).unwrap();
    let mut ops = BTreeSet::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for method in item.as_object().unwrap().keys() {
            if [
                "get", "put", "post", "delete", "patch", "head", "options", "trace",
            ]
            .contains(&method.as_str())
            {
                ops.insert((method.to_ascii_uppercase(), path.clone()));
            }
        }
    }
    ops
}

#[test]
fn matrix_covers_openapi_exactly() {
    let documented = documented();
    let mut listed = BTreeSet::new();
    for (method, path, _) in MATRIX {
        assert!(
            listed.insert((method.to_string(), path.to_string())),
            "ligne en double : {method} {path}"
        );
    }
    let missing: Vec<_> = documented.difference(&listed).collect();
    assert!(
        missing.is_empty(),
        "endpoints de openapi() sans ligne dans MATRIX : {missing:?}"
    );
    let stale: Vec<_> = listed.difference(&documented).collect();
    assert!(
        stale.is_empty(),
        "lignes de MATRIX hors openapi() : {stale:?}"
    );
    for (method, path, _) in OUTSIDE_OPENAPI {
        assert!(
            !documented.contains(&(method.to_string(), path.to_string())),
            "{method} {path} est documente : le deplacer dans MATRIX"
        );
    }
}

/// Colonne `db` : niveaux du choix D1 du plan de la tranche 3 (et non ceux
/// de la maquette, qui donne 1 au developpeur).
#[test]
fn matrix_db_column_follows_d1() {
    for (role, expected) in [
        (Role::Owner, A),
        (Role::Admin, A),
        (Role::Ops, W),
        (Role::Developer, W),
        (Role::Viewer, Rd),
    ] {
        assert_eq!(authz::level(role, Databases), expected, "{role:?}");
    }
}

#[test]
fn only_health_setup_and_auth_are_session_free_under_api() {
    for (method, path, guard) in MATRIX.iter().chain(OUTSIDE_OPENAPI) {
        if let Public(reason) = guard {
            assert!(!reason.is_empty(), "{method} {path} : raison manquante");
            assert!(
                session_free_api_path(path) || !path.starts_with("/api/"),
                "{method} {path} ne peut pas etre sans session"
            );
        }
    }
}

fn expected_allowed(guard: Guard, role: Role) -> bool {
    match guard {
        Public(_) | Session => true,
        R(resource, level) => authz::allowed(role, resource, level),
        Owner => authz::allowed(role, Settings, A) && role == Role::Owner,
        Link => authz::allowed(role, Databases, W) && authz::allowed(role, Variables, W),
    }
}

/// Chemin concret : identifiants inexistants.
fn concrete(path: &str) -> String {
    path.split('/')
        .map(|segment| match segment {
            "{token}" => "inconnu".to_string(),
            "{key}" | "{arg}" | "{variable}" => "INCONNUE".to_string(),
            s if s.starts_with('{') => Uuid::new_v4().to_string(),
            s => s.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

async fn session(state: &AppState, role: Role, n: usize) -> (String, String) {
    let email = format!("{}@example.com", role.as_str());
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) VALUES ($1, $2, $3, $4, 'Test', now())",
    )
    .bind(Uuid::new_v4())
    .bind(&email)
    .bind(password::hash(PASSWORD).unwrap())
    .bind(role.as_str())
    .execute(&state.db)
    .await
    .unwrap();
    // Un pair par connexion : aucune limite de debit partagee.
    let peer = format!("203.0.113.{}:50000", 10 + n);
    let r = call(
        state,
        "POST",
        "/api/auth/login",
        Req {
            peer: Some(&peer),
            body: Some(json!({ "email": email, "password": PASSWORD })),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 200, "connexion {role:?} : {}", r.raw);
    (r.token(), r.csrf())
}

fn headers<'a>() -> Vec<(&'a str, String)> {
    vec![("host", HOST.to_string()), ("origin", ORIGIN.to_string())]
}

#[tokio::test]
async fn every_endpoint_enforces_its_guard() {
    let (state, _pg) = common::state().await;
    let mut sessions = Vec::new();
    for (n, role) in ROLES.into_iter().enumerate() {
        sessions.push((role, session(&state, role, n).await));
    }
    let forged = "sans-session-valide";
    let forged_csrf = csrf::token_for(forged);

    let mut failures = Vec::new();
    for &(method, template, guard) in MATRIX.iter().chain(OUTSIDE_OPENAPI) {
        let path = concrete(template);

        // Sans session.
        let r = match guard {
            // Appele tel quel, sans cookie : il ne doit pas echouer en 5xx.
            Public(_) => {
                call(
                    &state,
                    method,
                    &path,
                    Req {
                        headers: headers(),
                        ..Req::default()
                    },
                )
                .await
            }
            _ => {
                call(
                    &state,
                    method,
                    &path,
                    Req {
                        cookie: Some(forged),
                        csrf: Some(&forged_csrf),
                        headers: headers(),
                        ..Req::default()
                    },
                )
                .await
            }
        };
        match guard {
            Public(_) if r.status >= 500 => {
                failures.push(format!("{method} {template} sans session : {}", r.status))
            }
            Public(_) => {}
            _ if r.status != 401 || r.code() != "unauthenticated" => failures.push(format!(
                "{method} {template} sans session : {} {} (401 attendu)",
                r.status, r.raw
            )),
            _ => {}
        }
        if let Public(_) = guard {
            continue;
        }

        // Chaque role.
        for (role, (token, csrf_token)) in &sessions {
            let r = call(
                &state,
                method,
                &path,
                Req {
                    cookie: Some(token),
                    csrf: Some(csrf_token),
                    headers: headers(),
                    // Ajouter un second facteur redemande le mot de passe.
                    body: matches!(
                        template,
                        "/api/me/mfa/totp/start" | "/api/me/webauthn/register/options"
                    )
                    .then(|| json!({ "current_password": PASSWORD })),
                    ..Req::default()
                },
            )
            .await;
            let allowed = expected_allowed(guard, *role);
            let ok = if allowed {
                r.status != 401 && r.status != 403 && r.status < 500
            } else {
                r.status == 403
                    && (r.code() == "forbidden"
                        || (matches!(guard, Link) && r.code() == "link_forbidden"))
            };
            if !ok {
                failures.push(format!(
                    "{method} {template} {role:?} : {} {} ({})",
                    r.status,
                    r.raw,
                    if allowed { "autorise" } else { "403 attendu" }
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Routes declarees dans le code (`.route("chemin", get(..).post(..))`),
/// lues dans `src/` : le routeur axum n'expose pas sa table. Parametres
/// normalises (`{}`), comme pour la comparaison avec `openapi()`.
fn declared_routes() -> BTreeSet<(String, String)> {
    fn walk(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut routes = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for (start, _) in text.match_indices(".route(") {
            let args = &text[start + ".route(".len()..];
            // Fin de l'appel : parenthese fermante au meme niveau.
            let mut depth = 1;
            let end = args
                .char_indices()
                .find_map(|(i, c)| {
                    match c {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    (depth == 0).then_some(i)
                })
                .unwrap();
            let args = &args[..end];
            let Some(open) = args.find('"') else { continue };
            let rest = &args[open + 1..];
            let close = rest.find('"').unwrap();
            let path = normalize(&rest[..close]);
            let handlers = &rest[close + 1..];
            let mut found = false;
            for method in ["get", "post", "put", "patch", "delete"] {
                for (i, _) in handlers.match_indices(&format!("{method}(")) {
                    let before = handlers[..i].chars().last();
                    if before.is_none_or(|c| !c.is_alphanumeric() && c != '_') {
                        routes.insert((method.to_ascii_uppercase(), path.clone()));
                        found = true;
                    }
                }
            }
            assert!(
                found,
                "{} : route sans methode lue ({path})",
                file.display()
            );
        }
    }
    routes
}

fn normalize(path: &str) -> String {
    path.split('/')
        .map(|s| if s.starts_with('{') { "{}" } else { s })
        .collect::<Vec<_>>()
        .join("/")
}

/// Toute route du routeur est soit dans `openapi()` (donc `MATRIX`), soit
/// dans `OUTSIDE_OPENAPI` : aucune route ne peut echapper a la matrice.
#[test]
fn every_router_route_is_in_the_matrix() {
    let mut known: BTreeSet<(String, String)> = documented()
        .into_iter()
        .map(|(m, p)| (m, normalize(&p)))
        .collect();
    for (method, path, _) in OUTSIDE_OPENAPI {
        known.insert((method.to_string(), normalize(path)));
    }
    let declared = declared_routes();
    assert!(declared.len() > 50, "lecture des routes : {declared:?}");
    let missing: Vec<_> = declared.difference(&known).collect();
    assert!(
        missing.is_empty(),
        "routes du routeur hors openapi() et hors OUTSIDE_OPENAPI : {missing:?}"
    );
    let unrouted: Vec<_> = known.difference(&declared).collect();
    assert!(unrouted.is_empty(), "lignes sans route : {unrouted:?}");
}

/// Le defi ACME http-01 est servi par le proxy du noeud, jamais par le plan
/// de controle : ni jeton, ni repli de l'interface sur ce chemin.
#[tokio::test]
async fn control_plane_does_not_serve_acme_challenges() {
    let (state, _pg) = common::state().await;
    for (method, path) in [
        ("GET", "/.well-known/acme-challenge/inconnu"),
        ("GET", "/.well-known/acme-challenge/"),
    ] {
        let r = call(
            &state,
            method,
            path,
            Req {
                headers: headers(),
                ..Req::default()
            },
        )
        .await;
        assert_eq!(r.status, 404, "{method} {path} : {} {}", r.raw, r.status);
    }
}

/// Sans aucun cookie ni jeton CSRF : jamais de reponse 2xx d'une route
/// protegee (401 `unauthenticated`, ou 403 CSRF pour une ecriture).
#[tokio::test]
async fn protected_routes_refuse_a_request_without_cookie() {
    let (state, _pg) = common::state().await;
    let mut failures = Vec::new();
    for &(method, template, guard) in MATRIX.iter().chain(OUTSIDE_OPENAPI) {
        if let Public(_) = guard {
            continue;
        }
        let r = call(
            &state,
            method,
            &concrete(template),
            Req {
                headers: headers(),
                ..Req::default()
            },
        )
        .await;
        let refused = (r.status == 401 && r.code() == "unauthenticated")
            || (method != "GET"
                && r.status == 403
                && r.code().as_str().is_some_and(|c| c.starts_with("csrf")));
        if !refused {
            failures.push(format!("{method} {template} : {} {}", r.status, r.raw));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Identifiant du compte d'une session.
async fn me_id(state: &AppState, session: &(String, String)) -> Uuid {
    let r = send(state, session, "GET", "/api/me", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    Uuid::parse_str(r.json()["id"].as_str().expect("id")).unwrap()
}

async fn member(state: &AppState, role: Role) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) VALUES ($1, $2, $3, $4, 'Cible', now())",
    )
    .bind(id)
    .bind(format!("cible-{}@example.com", id.simple()))
    .bind(password::hash(PASSWORD).unwrap())
    .bind(role.as_str())
    .execute(&state.db)
    .await
    .unwrap();
    id
}

async fn send(
    state: &AppState,
    session: &(String, String),
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> common::api::Reply {
    call(
        state,
        method,
        path,
        Req {
            cookie: Some(&session.0),
            csrf: Some(&session.1),
            headers: headers(),
            body,
            ..Req::default()
        },
    )
    .await
}

/// Lien de reinitialisation et remise a zero du second facteur : jamais pour
/// son propre compte, quel que soit le role.
#[tokio::test]
async fn reset_routes_refuse_the_actors_own_account() {
    let (state, _pg) = common::state().await;
    for (n, role) in [Role::Owner, Role::Admin].into_iter().enumerate() {
        let me = session(&state, role, n).await;
        let id = me_id(&state, &me).await;
        let r = send(
            &state,
            &me,
            "POST",
            &format!("/api/team/members/{id}/reset-link"),
            None,
        )
        .await;
        assert_eq!(r.status, 403, "{role:?} {}", r.raw);
        assert_eq!(r.code(), "use_password_change", "{role:?} {}", r.raw);
        let r = send(
            &state,
            &me,
            "POST",
            &format!("/api/team/members/{id}/reset-mfa"),
            Some(json!({ "password": PASSWORD })),
        )
        .await;
        assert_eq!(r.status, 403, "{role:?} {}", r.raw);
        assert_eq!(r.code(), "use_profile", "{role:?} {}", r.raw);
    }
}

/// `Role::can_manage` est applique a la cible reelle : seuls l'owner (tous
/// les roles) et l'admin (ops, developer, viewer) agissent sur un membre ;
/// les autres roles sont deja refuses par la matrice.
#[tokio::test]
async fn member_routes_apply_can_manage_to_the_target() {
    let (state, _pg) = common::state().await;
    for (n, actor) in ROLES.into_iter().enumerate() {
        let me = session(&state, actor, n).await;
        for target in ROLES {
            for (method, suffix) in [("POST", "/reset-link"), ("PATCH", ""), ("DELETE", "")] {
                let id = member(&state, target).await;
                let body = (method == "PATCH").then(|| json!({ "role": "viewer" }));
                let r = send(
                    &state,
                    &me,
                    method,
                    &format!("/api/team/members/{id}{suffix}"),
                    body,
                )
                .await;
                let expected = authz::allowed(actor, Team, A) && actor.can_manage(target);
                assert_eq!(
                    r.status != 403,
                    expected,
                    "{actor:?} {method} sur un {target:?} : {} {}",
                    r.status,
                    r.raw
                );
                assert!(r.status < 500, "{actor:?} {method} {target:?} : {}", r.raw);
            }
        }
    }
}

/// Session restreinte a l'enrolement (2FA imposee, compte sans 2FA) : toute
/// route protegee la refuse (403 `mfa_enrollment_required`), sauf les cinq
/// routes d'enrolement.
#[tokio::test]
async fn enrollment_session_is_refused_by_every_protected_route() {
    let (state, _pg) = common::state().await;
    let me = session(&state, Role::Owner, 0).await;
    sqlx::query("UPDATE sessions SET enrollment_required = true")
        .execute(&state.db)
        .await
        .unwrap();
    const OPEN: [(&str, &str); 5] = [
        ("GET", "/api/me"),
        ("POST", "/api/me/mfa/totp/start"),
        ("POST", "/api/me/mfa/totp/confirm"),
        ("POST", "/api/me/webauthn/register/options"),
        ("POST", "/api/me/webauthn/register/verify"),
    ];
    let mut failures = Vec::new();
    for &(method, template, guard) in MATRIX.iter().chain(OUTSIDE_OPENAPI) {
        if let Public(_) = guard {
            continue;
        }
        let r = send(&state, &me, method, &concrete(template), None).await;
        let refused = r.status == 403 && r.code() == "mfa_enrollment_required";
        let open = OPEN.contains(&(method, template));
        if refused == open {
            failures.push(format!(
                "{method} {template} : {} {} ({})",
                r.status,
                r.raw,
                if open {
                    "ouverte attendue"
                } else {
                    "refus attendu"
                }
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Les schemas de securite sont declares et les routes sans session sont
/// exactement celles que la matrice declare publiques.
#[test]
fn openapi_security_matches_the_guards() {
    let doc = serde_json::to_value(api_types::openapi()).unwrap();
    let schemes = &doc["components"]["securitySchemes"];
    assert_eq!(schemes["sessionCookie"]["in"], "cookie");
    assert_eq!(schemes["sessionCookie"]["name"], "__Host-ciphera_session");
    assert_eq!(schemes["csrfHeader"]["in"], "header");
    assert_eq!(schemes["csrfHeader"]["name"], "X-CSRF-Token");
    // Routes sans role qui lisent pourtant un cookie : la deconnexion et le
    // second facteur (session en attente de MFA).
    const READS_COOKIE: [&str; 4] = [
        "/api/auth/logout",
        "/api/auth/mfa/verify",
        "/api/auth/recovery-code",
        "/api/auth/mfa/methods",
    ];
    // Cookie facultatif : mode `second_factor` ou connexion par passkey.
    const OPTIONAL_COOKIE: [&str; 2] = [
        "/api/auth/webauthn/assert/options",
        "/api/auth/webauthn/assert/verify",
    ];
    for &(method, path, guard) in MATRIX {
        let op = &doc["paths"][path][method.to_ascii_lowercase()];
        let security = op["security"]
            .as_array()
            .unwrap_or_else(|| panic!("{method} {path} : security absent"));
        // L'en-tete CSRF est exige exactement quand la couche CSRF l'exige.
        let csrf_needed = csrf::is_protected(&method.parse().unwrap(), path);
        if OPTIONAL_COOKIE.contains(&path) {
            assert_eq!(security.len(), 2, "{method} {path}");
            assert!(
                security[0].as_object().unwrap().is_empty(),
                "{method} {path}"
            );
            assert!(
                security[1].get("sessionCookie").is_some(),
                "{method} {path}"
            );
            assert!(!csrf_needed, "{method} {path}");
            continue;
        }
        let needs_cookie = !matches!(guard, Public(_)) || READS_COOKIE.contains(&path);
        if !needs_cookie {
            assert!(security.is_empty(), "{method} {path} : sans session");
            assert!(
                !csrf_needed,
                "{method} {path} : CSRF sur une route sans session"
            );
            continue;
        }
        assert_eq!(security.len(), 1, "{method} {path}");
        let req = security[0].as_object().unwrap();
        assert!(req.contains_key("sessionCookie"), "{method} {path}");
        assert_eq!(
            req.contains_key("csrfHeader"),
            csrf_needed,
            "{method} {path} : en-tete CSRF"
        );
    }
}
