//! Detection de l'assistant « Nouveau projet » : branches d'un depot,
//! fichiers Compose d'une branche et services d'un fichier, lus en direct
//! par la GitHub App.
//!
//! - Developer et plus (`Require<Projects, Write>`, comme la liste des
//!   depots) ; [`public_limit::GITHUB_SCAN_PER_USER`] appels par minute et
//!   par compte, comptes avant toute lecture en base ou appel a GitHub.
//! - Le depot doit etre accessible a une installation de l'App de
//!   l'instance : jeton d'installation limite a ce depot, en lecture du
//!   contenu (`repository_token`), sinon `github_repo_not_found`.
//! - Seul un fichier dont le nom est celui d'un fichier Compose est lu
//!   (jamais un `.env` ni un autre fichier du depot), 256 Kio au plus.
//! - La reponse ne porte que des noms de services et des indices (voir
//!   `detect`) : jamais le contenu du fichier ni une valeur de variable.
//!
//! [`public_limit::GITHUB_SCAN_PER_USER`]: crate::http::public_limit::GITHUB_SCAN_PER_USER

use api_types::github::{
    ComposeFileEntry, ComposeFileKind, ComposeFiles, ComposeRole, ComposeServiceInfo,
    ComposeServices, GithubBranches,
};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use shared::error::ApiError;
use zeroize::Zeroizing;

use super::app::{FileContent, GithubError};
use super::detect::{self, FileKind, ParseError, Role};
use super::{load, not_connected};
use crate::auth::internal;
use crate::authz::{Require, lvl, res};
use crate::secrets::labels;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/git/providers/github/branches", get(branches))
        .route(
            "/api/git/providers/github/compose-files",
            get(compose_files),
        )
        .route(
            "/api/git/providers/github/compose-services",
            get(compose_services),
        )
}

#[derive(Deserialize)]
struct ScanQuery {
    repo: Option<String>,
    branch: Option<String>,
    path: Option<String>,
}

fn invalid(message: &str) -> ApiError {
    ApiError::new(422, "validation_failed", message)
}

fn repo_not_found() -> ApiError {
    ApiError::new(
        404,
        "github_repo_not_found",
        "Dépôt introuvable, ou la GitHub App n'y est pas installée.",
    )
}

fn branch_not_found() -> ApiError {
    ApiError::new(
        404,
        "github_branch_not_found",
        "Branche introuvable dans ce dépôt.",
    )
}

fn file_not_found() -> ApiError {
    ApiError::new(
        404,
        "compose_file_not_found",
        "Fichier Compose introuvable sur cette branche.",
    )
}

fn access_denied() -> ApiError {
    ApiError::new(
        403,
        "github_access_denied",
        "GitHub refuse l'accès à ce contenu : vérifiez les droits de la GitHub App sur ce dépôt.",
    )
}

fn github_rate_limited() -> ApiError {
    ApiError::new(
        503,
        "github_rate_limited",
        "GitHub limite les requêtes pour le moment. Réessayez dans quelques minutes.",
    )
}

/// Erreur GitHub : 404 (et 409/422, depot vide ou reference invalide) vers
/// `not_found`, limite de debit vers `github_rate_limited`, autre 403 vers
/// `github_access_denied`, le reste comme les autres routes GitHub.
fn github_error(e: GithubError, context: &str, not_found: fn() -> ApiError) -> ApiError {
    match e {
        GithubError::Status(404 | 409 | 422) => not_found(),
        GithubError::RateLimited => {
            tracing::warn!("{context} : limite de l'API GitHub");
            github_rate_limited()
        }
        GithubError::Status(403) => {
            tracing::warn!("{context} : acces refuse par GitHub");
            access_denied()
        }
        other => other.into_api(context),
    }
}

/// Plafond par compte : `Some(reponse 429)` au-dela.
fn refused(state: &AppState, user: uuid::Uuid) -> Option<Response> {
    let retry_after = state.public_limits.github_scan(user).err()?;
    let mut res = ApiError::new(
        429,
        "rate_limited",
        "Trop de requêtes de détection. Réessayez dans un instant.",
    )
    .into_response();
    res.headers_mut()
        .insert(header::RETRY_AFTER, retry_after.into());
    Some(res)
}

fn repo_of(q: &ScanQuery) -> Result<String, ApiError> {
    let raw = q
        .repo
        .as_deref()
        .ok_or_else(|| invalid("Dépôt manquant."))?;
    shared::validate::repository(raw).map_err(invalid)
}

fn branch_of(q: &ScanQuery) -> Result<String, ApiError> {
    let branch = q
        .branch
        .as_deref()
        .map(str::trim)
        .ok_or_else(|| invalid("Branche manquante."))?;
    shared::validate::branch(branch).map_err(invalid)?;
    Ok(branch.to_string())
}

/// Chemin d'un fichier Compose : chemin valide dont le nom est celui d'un
/// fichier Compose (aucun autre fichier du depot n'est lu).
fn compose_path_of(q: &ScanQuery) -> Result<String, ApiError> {
    let path = q
        .path
        .as_deref()
        .map(str::trim)
        .ok_or_else(|| invalid("Fichier Compose manquant."))?;
    shared::validate::path(path).map_err(invalid)?;
    let name = path.rsplit('/').next().unwrap_or(path);
    if detect::compose_kind(name).is_none() {
        return Err(invalid(
            "Nom de fichier Compose attendu (compose.yaml, docker-compose.yml, compose.prod.yml…).",
        ));
    }
    Ok(path.to_string())
}

/// Jeton d'installation limite a `repository` (lecture du contenu).
async fn repo_token(state: &AppState, repository: &str) -> Result<Zeroizing<String>, ApiError> {
    let app = load(&state.db)
        .await
        .map_err(|e| internal("lecture de la GitHub App", e))?
        .ok_or_else(not_connected)?;
    let pem = state
        .secrets
        .open_bound(labels::GITHUB_PRIVATE_KEY, &app.private_key_sealed)
        .map_err(|e| internal("ouverture de la cle de la GitHub App", e))?;
    let now = state.clock.unix_secs() as i64;
    state
        .github
        .repository_token(
            &state.cfg.github_api_url,
            app.app_id,
            &pem,
            repository,
            None,
            now,
        )
        .await
        .map_err(|e| github_error(e, "jeton du depot GitHub", repo_not_found))?
        .ok_or_else(repo_not_found)
}

/// Commit en tete de `branch`.
async fn head(
    state: &AppState,
    repository: &str,
    branch: &str,
    token: &str,
) -> Result<String, ApiError> {
    state
        .github
        .branch_head(&state.cfg.github_api_url, repository, branch, Some(token))
        .await
        .map_err(|e| github_error(e, "tete de branche GitHub", branch_not_found))
}

/// `GET /api/git/providers/github/branches?repo=`
async fn branches(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    query: Result<Query<ScanQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    if let Some(res) = refused(&state, auth.user.id) {
        return Ok(res);
    }
    let Query(q) = query.map_err(|_| invalid("Paramètres invalides."))?;
    let repository = repo_of(&q)?;
    let token = repo_token(&state, &repository).await?;
    let base = &state.cfg.github_api_url;
    let default_branch = state
        .github
        .default_branch(base, &repository, &token)
        .await
        .map_err(|e| github_error(e, "depot GitHub", repo_not_found))?;
    let (mut names, truncated) = state
        .github
        .branches(base, &repository, &token)
        .await
        .map_err(|e| github_error(e, "branches GitHub", repo_not_found))?;
    names.retain(|n| *n != default_branch);
    names.sort_by_key(|n| n.to_ascii_lowercase());
    names.insert(0, default_branch.clone());
    Ok(Json(GithubBranches {
        branches: names,
        default_branch,
        truncated,
    })
    .into_response())
}

/// `GET /api/git/providers/github/compose-files?repo=&branch=`
async fn compose_files(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    query: Result<Query<ScanQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    if let Some(res) = refused(&state, auth.user.id) {
        return Ok(res);
    }
    let Query(q) = query.map_err(|_| invalid("Paramètres invalides."))?;
    let repository = repo_of(&q)?;
    let branch = branch_of(&q)?;
    let token = repo_token(&state, &repository).await?;
    let sha = head(&state, &repository, &branch, &token).await?;
    let (paths, tree_truncated) = state
        .github
        .tree_files(&state.cfg.github_api_url, &repository, &sha, &token)
        .await
        .map_err(|e| github_error(e, "arbre Git GitHub", branch_not_found))?;
    let found = detect::select_files(paths.iter().map(String::as_str));
    Ok(Json(ComposeFiles {
        files: found
            .files
            .into_iter()
            .map(|(path, kind)| ComposeFileEntry {
                path,
                kind: match kind {
                    FileKind::Canonical => ComposeFileKind::Canonical,
                    FileKind::Variant => ComposeFileKind::Variant,
                    FileKind::Override => ComposeFileKind::Override,
                },
            })
            .collect(),
        default_path: found.default_path,
        truncated: tree_truncated || found.capped,
    })
    .into_response())
}

fn role(r: Role) -> ComposeRole {
    match r {
        Role::App => ComposeRole::App,
        Role::Proxy => ComposeRole::Proxy,
        Role::Database => ComposeRole::Database,
        Role::Cache => ComposeRole::Cache,
        Role::Queue => ComposeRole::Queue,
        Role::Storage => ComposeRole::Storage,
        Role::Search => ComposeRole::Search,
        Role::Mail => ComposeRole::Mail,
        Role::Antivirus => ComposeRole::Antivirus,
        Role::Monitoring => ComposeRole::Monitoring,
        Role::Job => ComposeRole::Job,
        Role::Worker => ComposeRole::Worker,
        Role::Other => ComposeRole::Other,
    }
}

/// `GET /api/git/providers/github/compose-services?repo=&branch=&path=`
async fn compose_services(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    query: Result<Query<ScanQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    if let Some(res) = refused(&state, auth.user.id) {
        return Ok(res);
    }
    let Query(q) = query.map_err(|_| invalid("Paramètres invalides."))?;
    let repository = repo_of(&q)?;
    let branch = branch_of(&q)?;
    let path = compose_path_of(&q)?;
    let token = repo_token(&state, &repository).await?;
    let sha = head(&state, &repository, &branch, &token).await?;
    let content = state
        .github
        .file_content(
            &state.cfg.github_api_url,
            &repository,
            &path,
            &sha,
            &token,
            detect::MAX_FILE_BYTES,
        )
        .await
        .map_err(|e| github_error(e, "fichier Compose GitHub", file_not_found))?;
    let bytes = match content {
        FileContent::Bytes(bytes) => bytes,
        FileContent::NotFile => return Err(file_not_found()),
        FileContent::TooLarge => {
            return Err(ApiError::new(
                422,
                "compose_file_too_large",
                "Fichier Compose trop volumineux (256 Kio au plus).",
            ));
        }
    };
    let unreadable = || {
        ApiError::new(
            422,
            "compose_file_invalid",
            "Fichier Compose illisible (YAML invalide ou trop complexe).",
        )
    };
    let text = String::from_utf8(bytes).map_err(|_| unreadable())?;
    // Analyse bornee mais couteuse en CPU : hors de la boucle asynchrone.
    let analyzed =
        tokio::task::spawn_blocking(move || detect::parse(&text).map(|d| detect::analyze(&d)))
            .await
            .map_err(|e| internal("analyse du fichier Compose", e))?;
    let services = analyzed.map_err(|e| match e {
        ParseError::Invalid | ParseError::TooComplex => unreadable(),
    })?;
    let recommended = services
        .iter()
        .find(|s| s.recommended)
        .map(|s| s.name.clone());
    Ok(Json(ComposeServices {
        services: services
            .into_iter()
            .map(|s| ComposeServiceInfo {
                name: s.name,
                role: role(s.role),
                hint: s.hint,
                ports: s.ports,
                build: s.build,
                healthcheck: s.healthcheck,
                image: s.image,
                recommended: s.recommended,
            })
            .collect(),
        recommended,
    })
    .into_response())
}
