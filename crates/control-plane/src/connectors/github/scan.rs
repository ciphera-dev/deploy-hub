//! Detection de l'assistant « Nouveau projet » : branches d'un depot,
//! fichiers Compose d'une branche et services d'un fichier, lus en direct
//! par la GitHub App.
//!
//! - Developer et plus (`Require<Projects, Write>`, comme la liste des
//!   depots) ; [`public_limit::GITHUB_SCAN_PER_USER`] appels a GitHub par
//!   minute et par compte (chaque route compte ses appels au plus sans
//!   cache), et [`public_limit::GITHUB_SCAN_GLOBAL`] pour toute
//!   l'instance, comptes avant toute lecture en base ou appel a GitHub.
//! - Resultats gardes quelques minutes (`super::cache`) : branches et tete
//!   de branche peu de temps, fichiers et services par commit. Le jeton du
//!   depot est obtenu avant de lire ce cache, mais il vient lui-meme du
//!   cache des jetons (jusqu'a 55 min environ) sans nouvel appel a GitHub :
//!   c'est le webhook `installation` / `installation_repositories` (depot
//!   retire ou ajoute, installation supprimee) qui vide jetons,
//!   installations et resultats de detection.
//! - Le depot doit etre accessible a une installation de l'App de
//!   l'instance : jeton d'installation limite a ce depot, en lecture du
//!   contenu (`repository_token`), sinon `github_repo_not_found`.
//! - Seul un fichier dont le nom est celui d'un fichier Compose est lu
//!   (jamais un `.env` ni un autre fichier du depot), 256 Kio au plus.
//!   L'analyse (`compose-analysis`) lit en plus l'arbre du commit, les
//!   Dockerfiles presents des services construits (nom contenant
//!   `dockerfile`, 128 Kio, 4 au plus), `.env.example` (64 Kio, noms et
//!   indices de format seulement) et, pour les indices de format des secrets
//!   (C9), au plus 6 fichiers presents dans l'arbre et choisis par nom
//!   (`.env.sample`, `src/env.ts`, `config/*.ts`, `settings.py`…, 64 Kio
//!   chacun, 256 Kio en tout, faits seulement) ; jamais `.env`.
//! - L'analyse hors Compose (`env-analysis`) lit le Dockerfile demande et
//!   les modeles `.env.example`, `.env.sample`, `.env.template` a cote de
//!   lui et a la racine, dans les memes bornes (6 fichiers, 64 Kio chacun,
//!   256 Kio en tout) : noms des variables et schemas d'URL seulement
//!   (`database_detect`), jamais une valeur.
//! - La reponse ne porte que des noms de services et des indices (voir
//!   `detect` et `compose_analysis`) : jamais le contenu du fichier ni une
//!   valeur de variable.
//!
//! [`public_limit::GITHUB_SCAN_PER_USER`]: crate::http::public_limit::GITHUB_SCAN_PER_USER
//! [`public_limit::GITHUB_SCAN_GLOBAL`]: crate::http::public_limit::GITHUB_SCAN_GLOBAL

use api_types::github::{
    ComposeFileEntry, ComposeFileKind, ComposeFiles, ComposeRole, ComposeServiceInfo,
    ComposeServices, EnvAnalysis, GithubBranches,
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
use super::cache::{AnalysisOutcome, ServicesOutcome};
use super::compose_analysis;
use super::database_detect;
use super::detect::{self, FileKind, ParseError, Role};
use super::env_hints;
use super::{load, not_connected};
use crate::auth::internal;
use crate::authz::{Require, lvl, res};
use crate::http::public_limit;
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
        .route(
            "/api/git/providers/github/compose-analysis",
            get(compose_analysis),
        )
        .route("/api/git/providers/github/env-analysis", get(env_analysis))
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

/// Plafonds par compte et de l'instance, comptes en appels a GitHub (`cost`
/// au plus pour cette route) : `Some(reponse 429)` au-dela.
fn refused(state: &AppState, user: uuid::Uuid, cost: u32) -> Option<Response> {
    let retry_after = state.public_limits.github_scan(user, cost).err()?;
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

/// Commit en tete de `branch` (cache court).
async fn head(
    state: &AppState,
    repository: &str,
    branch: &str,
    token: &str,
) -> Result<String, ApiError> {
    let key = (repository.to_ascii_lowercase(), branch.to_string());
    if let Some(sha) = state.github.scan.heads.get(&key) {
        return Ok(sha);
    }
    let sha = state
        .github
        .branch_head(&state.cfg.github_api_url, repository, branch, Some(token))
        .await
        .map_err(|e| github_error(e, "tete de branche GitHub", branch_not_found))?;
    state.github.scan.heads.insert(key, sha.clone());
    Ok(sha)
}

/// `GET /api/git/providers/github/branches?repo=`
async fn branches(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    query: Result<Query<ScanQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    if let Some(res) = refused(&state, auth.user.id, public_limit::GITHUB_SCAN_COST) {
        return Ok(res);
    }
    let Query(q) = query.map_err(|_| invalid("Paramètres invalides."))?;
    let repository = repo_of(&q)?;
    let token = repo_token(&state, &repository).await?;
    let key = repository.to_ascii_lowercase();
    if let Some(cached) = state.github.scan.branches.get(&key) {
        return Ok(Json(cached).into_response());
    }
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
    let found = GithubBranches {
        branches: names,
        default_branch,
        truncated,
    };
    state.github.scan.branches.insert(key, found.clone());
    Ok(Json(found).into_response())
}

/// `GET /api/git/providers/github/compose-files?repo=&branch=`
async fn compose_files(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    query: Result<Query<ScanQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    if let Some(res) = refused(&state, auth.user.id, public_limit::GITHUB_SCAN_COST) {
        return Ok(res);
    }
    let Query(q) = query.map_err(|_| invalid("Paramètres invalides."))?;
    let repository = repo_of(&q)?;
    let branch = branch_of(&q)?;
    let token = repo_token(&state, &repository).await?;
    let sha = head(&state, &repository, &branch, &token).await?;
    let key = (repository.to_ascii_lowercase(), sha.clone());
    if let Some(cached) = state.github.scan.files.get(&key) {
        return Ok(Json(cached).into_response());
    }
    let (paths, tree_truncated) = state
        .github
        .tree_files(&state.cfg.github_api_url, &repository, &sha, &token)
        .await
        .map_err(|e| github_error(e, "arbre Git GitHub", branch_not_found))?;
    let found = detect::select_files(paths.iter().map(String::as_str));
    drop(paths);
    let files = ComposeFiles {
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
    };
    state.github.scan.files.insert(key, files.clone());
    Ok(Json(files).into_response())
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
    if let Some(res) = refused(&state, auth.user.id, public_limit::GITHUB_SCAN_COST) {
        return Ok(res);
    }
    let Query(q) = query.map_err(|_| invalid("Paramètres invalides."))?;
    let repository = repo_of(&q)?;
    let branch = branch_of(&q)?;
    let path = compose_path_of(&q)?;
    let token = repo_token(&state, &repository).await?;
    let sha = head(&state, &repository, &branch, &token).await?;
    let key = (repository.to_ascii_lowercase(), sha.clone(), path.clone());
    let outcome = match state.github.scan.services.get(&key) {
        Some(outcome) => outcome,
        None => {
            let outcome = analyze_file(&state, &repository, &path, &sha, &token).await?;
            state.github.scan.services.insert(key, outcome.clone());
            outcome
        }
    };
    match outcome {
        ServicesOutcome::Found(services) => Ok(Json(services).into_response()),
        ServicesOutcome::NotFile => Err(file_not_found()),
        ServicesOutcome::TooLarge => Err(ApiError::new(
            422,
            "compose_file_too_large",
            "Fichier Compose trop volumineux (256 Kio au plus).",
        )),
        ServicesOutcome::Unreadable => Err(ApiError::new(
            422,
            "compose_file_invalid",
            "Fichier Compose illisible (YAML invalide ou trop complexe).",
        )),
        ServicesOutcome::TooManyServices => Err(ApiError::new(
            422,
            "compose_too_complex",
            "Fichier Compose trop complexe (200 services au plus).",
        )),
    }
}

/// `GET /api/git/providers/github/compose-analysis?repo=&branch=&path=`
async fn compose_analysis(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    query: Result<Query<ScanQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    // Requete validee avant le quota : un refus (`path=.env`…) n'appelle
    // jamais GitHub et ne coute rien. Le cout est encore preleve avant la
    // lecture du cache (sa cle demande la tete de branche).
    let Query(q) = query.map_err(|_| invalid("Paramètres invalides."))?;
    let repository = repo_of(&q)?;
    let branch = branch_of(&q)?;
    let path = compose_path_of(&q)?;
    if let Some(res) = refused(&state, auth.user.id, public_limit::GITHUB_ANALYSIS_COST) {
        return Ok(res);
    }
    let token = repo_token(&state, &repository).await?;
    let sha = head(&state, &repository, &branch, &token).await?;
    let key = (repository.to_ascii_lowercase(), sha.clone(), path.clone());
    let outcome = match state.github.scan.analyses.get(&key) {
        Some(outcome) => outcome,
        None => {
            let (outcome, bytes) = analysis_of(&state, &repository, &path, &sha, &token).await?;
            // Poids en octets : le cache des analyses est borne en taille.
            state
                .github
                .scan
                .analyses
                .insert_sized(key, outcome.clone(), bytes);
            outcome
        }
    };
    match outcome {
        AnalysisOutcome::Found(analysis) => Ok(Json(analysis.as_ref()).into_response()),
        AnalysisOutcome::NotFile => Err(file_not_found()),
        AnalysisOutcome::TooLarge => Err(too_large()),
        AnalysisOutcome::Unreadable => Err(unreadable()),
        AnalysisOutcome::TooManyServices => Err(too_complex()),
        AnalysisOutcome::TooBig => Err(ApiError::new(
            422,
            "compose_too_complex",
            "Fichier Compose trop complexe à analyser.",
        )),
    }
}

/// Dockerfile de `env-analysis` et s'il a ete demande : `Dockerfile` par
/// defaut, sinon un chemin valide (`./` en tete retire) dont le nom contient
/// `dockerfile` ou `containerfile` (aucun autre fichier du depot n'est
/// demande par ce parametre).
fn dockerfile_path_of(q: &ScanQuery) -> Result<(String, bool), ApiError> {
    let given = q
        .path
        .as_deref()
        .map(|p| {
            let mut p = p.trim();
            while let Some(rest) = p.strip_prefix("./") {
                p = rest;
            }
            p
        })
        .filter(|p| !p.is_empty());
    let path = given.unwrap_or("Dockerfile");
    shared::validate::path(path).map_err(invalid)?;
    if !compose_analysis::dockerfile_name_ok(path) {
        return Err(invalid(
            "Nom de Dockerfile attendu (Dockerfile, docker/app.Dockerfile…).",
        ));
    }
    Ok((path.to_string(), given.is_some()))
}

fn dockerfile_not_found() -> ApiError {
    ApiError::new(
        404,
        "file_not_found",
        "Dockerfile introuvable sur cette branche.",
    )
}

/// `GET /api/git/providers/github/env-analysis?repo=&branch=&path=`
async fn env_analysis(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    query: Result<Query<ScanQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    // Comme `compose-analysis` : requete validee avant le quota, cout
    // preleve avant la lecture du cache.
    let Query(q) = query.map_err(|_| invalid("Paramètres invalides."))?;
    let repository = repo_of(&q)?;
    let branch = branch_of(&q)?;
    let (dockerfile, given) = dockerfile_path_of(&q)?;
    if let Some(res) = refused(&state, auth.user.id, public_limit::GITHUB_ENV_ANALYSIS_COST) {
        return Ok(res);
    }
    let token = repo_token(&state, &repository).await?;
    let sha = head(&state, &repository, &branch, &token).await?;
    let key = (
        repository.to_ascii_lowercase(),
        sha.clone(),
        dockerfile.clone(),
    );
    if let Some(found) = state.github.scan.envs.get(&key) {
        return Ok(Json(found.as_ref()).into_response());
    }
    let (found, bytes) =
        env_analysis_of(&state, &repository, &dockerfile, given, &sha, &token).await?;
    let found = std::sync::Arc::new(found);
    state
        .github
        .scan
        .envs
        .insert_sized(key, found.clone(), bytes);
    Ok(Json(found.as_ref()).into_response())
}

/// Lit, au commit `sha`, le Dockerfile et les modeles d'environnement
/// choisis par nom dans l'arbre (`env_hints::env_analysis_paths`, bornes
/// de `env_hints`), puis en tire les noms de variables et les bases
/// attendues. Les textes sont oublies une fois les noms et schemas tires.
async fn env_analysis_of(
    state: &AppState,
    repository: &str,
    dockerfile: &str,
    given: bool,
    sha: &str,
    token: &str,
) -> Result<(EnvAnalysis, usize), ApiError> {
    let (tree, tree_truncated) = state
        .github
        .tree_files(&state.cfg.github_api_url, repository, sha, token)
        .await
        .map_err(|e| github_error(e, "arbre Git GitHub", branch_not_found))?;
    let tree: std::collections::HashSet<String> = tree.into_iter().collect();
    // Dockerfile demande, absent d'un arbre complet : erreur explicite (le
    // `Dockerfile` par defaut peut manquer, projet Railpack).
    if given && !tree_truncated && !tree.contains(dockerfile) {
        return Err(dockerfile_not_found());
    }
    let mut partial = tree_truncated;
    let mut texts: Vec<(String, String)> = Vec::new();
    let mut budget = env_hints::MAX_HINT_TOTAL_BYTES;
    for path in env_hints::env_analysis_paths(&tree, dockerfile) {
        if budget == 0 {
            partial = true;
            break;
        }
        let max = budget.min(env_hints::MAX_HINT_FILE_BYTES);
        match optional_text(state, repository, &path, sha, token, max).await? {
            Some(text) => {
                budget = budget.saturating_sub(text.len() as u64);
                texts.push((path, text));
            }
            // Trop gros, pas un fichier ou pas en UTF-8 : non lu.
            None => partial = true,
        }
    }
    drop(tree);
    let analysis = tokio::task::spawn_blocking(move || env_analysis_from(texts, partial))
        .await
        .map_err(|e| internal("analyse des variables du depot", e))?;
    let bytes = serde_json::to_vec(&analysis)
        .map_err(|e| internal("analyse des variables du depot", e))?
        .len();
    Ok((analysis, bytes))
}

/// Noms (Dockerfile puis modeles, [`database_detect::MAX_NAMES`] au plus),
/// schemas d'URL et bases attendues des fichiers lus.
fn env_analysis_from(texts: Vec<(String, String)>, partial: bool) -> EnvAnalysis {
    let mut truncated = partial;
    let mut names: Vec<String> = Vec::new();
    let mut schemes = std::collections::BTreeMap::new();
    for (path, text) in texts {
        let (found, found_schemes) = if env_hints::is_env_template(&path) {
            (
                compose_analysis::env_example_names(&text),
                database_detect::env_template_schemes(&text),
            )
        } else {
            let env = database_detect::dockerfile_env(&text);
            truncated |= env.truncated;
            (env.names, env.schemes)
        };
        drop(text);
        for (k, v) in found_schemes {
            schemes.entry(k).or_insert(v);
        }
        for n in found {
            if names.contains(&n) {
                continue;
            }
            if names.len() == database_detect::MAX_NAMES {
                truncated = true;
                break;
            }
            names.push(n);
        }
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let expected_databases = database_detect::expected(&refs, &[], false, &schemes)
        .iter()
        .map(database_detect::ExpectedDatabase::view)
        .collect();
    EnvAnalysis {
        variables: names,
        expected_databases,
        truncated,
    }
}

fn too_large() -> ApiError {
    ApiError::new(
        422,
        "compose_file_too_large",
        "Fichier Compose trop volumineux (256 Kio au plus).",
    )
}

fn unreadable() -> ApiError {
    ApiError::new(
        422,
        "compose_file_invalid",
        "Fichier Compose illisible (YAML invalide ou trop complexe).",
    )
}

fn too_complex() -> ApiError {
    ApiError::new(
        422,
        "compose_too_complex",
        "Fichier Compose trop complexe (200 services au plus).",
    )
}

/// Fichier texte borne du depot ; `None` s'il est absent, trop gros, pas
/// un fichier ou pas en UTF-8. Les erreurs de GitHub autres que 404
/// remontent.
async fn optional_text(
    state: &AppState,
    repository: &str,
    path: &str,
    sha: &str,
    token: &str,
    max: u64,
) -> Result<Option<String>, ApiError> {
    match state
        .github
        .file_content(&state.cfg.github_api_url, repository, path, sha, token, max)
        .await
    {
        Ok(FileContent::Bytes(bytes)) => Ok(String::from_utf8(bytes).ok()),
        Ok(FileContent::NotFile | FileContent::TooLarge) => Ok(None),
        Err(GithubError::Status(404)) => Ok(None),
        Err(e) => Err(github_error(e, "fichier du depot GitHub", file_not_found)),
    }
}

/// Lit `path` au commit `sha`, l'arbre (presence des `env_file`), les
/// Dockerfiles des services construits et les noms de `.env.example`, puis
/// analyse. Jamais `.env` : seuls des noms de Dockerfile et `.env.example`
/// sont demandes a cote du fichier Compose.
async fn analysis_of(
    state: &AppState,
    repository: &str,
    path: &str,
    sha: &str,
    token: &str,
) -> Result<(AnalysisOutcome, usize), ApiError> {
    let content = state
        .github
        .file_content(
            &state.cfg.github_api_url,
            repository,
            path,
            sha,
            token,
            detect::MAX_FILE_BYTES,
        )
        .await
        .map_err(|e| github_error(e, "fichier Compose GitHub", file_not_found))?;
    let bytes = match content {
        FileContent::Bytes(bytes) => bytes,
        FileContent::NotFile => return Ok((AnalysisOutcome::NotFile, 0)),
        FileContent::TooLarge => return Ok((AnalysisOutcome::TooLarge, 0)),
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok((AnalysisOutcome::Unreadable, 0));
    };
    let parsed = tokio::task::spawn_blocking(move || detect::parse(&text))
        .await
        .map_err(|e| internal("lecture du fichier Compose", e))?;
    let doc = match parsed {
        Ok(doc) => doc,
        Err(ParseError::TooManyServices) => return Ok((AnalysisOutcome::TooManyServices, 0)),
        Err(_) => return Ok((AnalysisOutcome::Unreadable, 0)),
    };

    let (tree, tree_truncated) = state
        .github
        .tree_files(&state.cfg.github_api_url, repository, sha, token)
        .await
        .map_err(|e| github_error(e, "arbre Git GitHub", branch_not_found))?;
    let tree: std::collections::HashSet<String> = tree.into_iter().collect();
    let mut ctx = compose_analysis::Context {
        tree_truncated,
        ..Default::default()
    };
    for dockerfile in compose_analysis::dockerfile_paths(&doc, path) {
        let text = if tree.contains(&dockerfile) {
            optional_text(
                state,
                repository,
                &dockerfile,
                sha,
                token,
                compose_analysis::MAX_DOCKERFILE_BYTES,
            )
            .await?
        } else {
            None
        };
        ctx.dockerfiles.insert(dockerfile, text);
    }
    // Textes des fichiers d'indices (C9), analyses plus bas hors de la
    // boucle asynchrone.
    let mut hint_texts: Vec<(String, String)> = Vec::new();
    let example = compose_analysis::env_example_path(path);
    if tree.contains(&example)
        && let Some(text) = optional_text(
            state,
            repository,
            &example,
            sha,
            token,
            compose_analysis::MAX_ENV_EXAMPLE_BYTES,
        )
        .await?
    {
        // Noms, schemas d'URL et indices de format seulement : le contenu
        // (valeurs d'exemple) est oublie apres l'analyse des indices.
        ctx.env_example = compose_analysis::env_example_names(&text);
        ctx.env_schemes = database_detect::env_template_schemes(&text);
        hint_texts.push((example, text));
    }
    // Indices de format des secrets (C9) : quelques fichiers choisis par nom
    // dans l'arbre, bornes en nombre et en taille ; faits seulement.
    let mut budget = env_hints::MAX_HINT_TOTAL_BYTES;
    for hint in env_hints::hint_paths(&tree, path) {
        if budget == 0 {
            break;
        }
        let max = budget.min(env_hints::MAX_HINT_FILE_BYTES);
        let Some(text) = optional_text(state, repository, &hint, sha, token, max).await? else {
            continue;
        };
        budget = budget.saturating_sub(text.len() as u64);
        hint_texts.push((hint, text));
    }
    ctx.tree = Some(tree);
    let compose_path = path.to_string();
    // Analyse (indices compris) bornee mais couteuse en CPU : hors de la
    // boucle asynchrone. Les textes sont oublies une fois les faits tires.
    let analyzed = tokio::task::spawn_blocking(move || {
        for (hint, text) in hint_texts {
            let facts = if env_hints::is_env_template(&hint) {
                env_hints::env_example_facts(&text)
            } else {
                env_hints::schema_facts(&text)
            };
            drop(text);
            if !facts.is_empty() {
                ctx.hints.push(env_hints::FileHints { path: hint, facts });
            }
        }
        compose_analysis::analyze(&doc, &compose_path, &ctx)
    })
    .await
    .map_err(|e| internal("analyse du fichier Compose", e))?;
    Ok(match analyzed {
        // Filet : listes deja bornees, mais la reponse et l'entree du cache
        // ne depassent jamais MAX_ANALYSIS_BYTES.
        Ok(analysis) => match compose_analysis::sized(analysis) {
            Some((analysis, bytes)) => {
                (AnalysisOutcome::Found(std::sync::Arc::new(analysis)), bytes)
            }
            None => (AnalysisOutcome::TooBig, 0),
        },
        Err(ParseError::TooManyServices) => (AnalysisOutcome::TooManyServices, 0),
        Err(ParseError::Invalid | ParseError::TooComplex) => (AnalysisOutcome::Unreadable, 0),
    })
}

/// Lit et analyse `path` au commit `sha`. Les erreurs de GitHub (reseau,
/// limite, droits) ne sont pas gardees en cache ; un fichier absent, trop
/// gros ou illisible l'est (contenu fixe pour ce commit).
async fn analyze_file(
    state: &AppState,
    repository: &str,
    path: &str,
    sha: &str,
    token: &str,
) -> Result<ServicesOutcome, ApiError> {
    let content = state
        .github
        .file_content(
            &state.cfg.github_api_url,
            repository,
            path,
            sha,
            token,
            detect::MAX_FILE_BYTES,
        )
        .await
        .map_err(|e| github_error(e, "fichier Compose GitHub", file_not_found))?;
    let bytes = match content {
        FileContent::Bytes(bytes) => bytes,
        FileContent::NotFile => return Ok(ServicesOutcome::NotFile),
        FileContent::TooLarge => return Ok(ServicesOutcome::TooLarge),
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(ServicesOutcome::Unreadable);
    };
    // Analyse bornee mais couteuse en CPU : hors de la boucle asynchrone.
    let analyzed =
        tokio::task::spawn_blocking(move || detect::parse(&text).and_then(|d| detect::analyze(&d)))
            .await
            .map_err(|e| internal("analyse du fichier Compose", e))?;
    let services = match analyzed {
        Ok(services) => services,
        Err(ParseError::Invalid | ParseError::TooComplex) => {
            return Ok(ServicesOutcome::Unreadable);
        }
        Err(ParseError::TooManyServices) => return Ok(ServicesOutcome::TooManyServices),
    };
    let recommended = services
        .iter()
        .find(|s| s.recommended)
        .map(|s| s.name.clone());
    Ok(ServicesOutcome::Found(ComposeServices {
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
    }))
}
