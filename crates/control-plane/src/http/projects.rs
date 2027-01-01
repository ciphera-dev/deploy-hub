//! Projets : `GET|POST /api/projects`, `GET|PATCH|DELETE /api/projects/{id}`.
//!
//! Lecture : viewer et plus ; creation et modification : developer et plus ;
//! suppression : owner et admin. Les ecritures passent par la couche CSRF.
//! Un projet cree recoit l'environnement `production` et son service. La
//! suppression envoie `RemoveDeployment` aux agents pour chacun de ses
//! deploiements (au mieux), efface les lignes de la base (cascade) et, dans
//! la meme transaction, inscrit le retrait du projet pour chaque serveur
//! (`project_removals`) : `RemoveProject` (conteneurs, reseau, volumes sur
//! demande avec `?purge_volumes=true`) part ensuite et repart a chaque
//! reconnexion jusqu'a l'accuse de l'agent. Nom, depot, branche, chemins et
//! image sont valides en liste blanche avant toute ecriture.

use std::collections::HashSet;

use api_types::projects::{
    Build, NewBuildArgConfirmation, NewProject, NewProjectVariable, ProjectCreated, Source,
    UpdateProject, VariableMode,
};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use shared::error::ApiError;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::internal;
use crate::authz::{Level, Require, Resource, allowed, forbidden, lvl, res};
use crate::connectors::github::app::{RepoLink, resolve_link};
use crate::domain::build_args;
use crate::domain::deployments::orchestrator;
use crate::domain::environments;
use crate::domain::projects::store::{self, Draft, PRODUCTION, StoreError};
use crate::domain::projects::validate;
use crate::domain::secret_gen;
use crate::domain::variables::{self as vars, VarError, Wanted};
use crate::state::AppState;
use zeroize::Zeroizing;

/// Corps au plus (variables de la creation comprises).
const MAX_BODY: usize = 1024 * 1024;
/// Variables au plus ecrites avec le projet.
const MAX_NEW_VARIABLES: usize = 200;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/projects", get(list).post(create))
        .route(
            "/api/projects/{id}",
            get(detail).patch(update).delete(remove),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

fn invalid(message: &str) -> ApiError {
    ApiError::new(422, "validation_failed", message)
}

fn not_found() -> ApiError {
    ApiError::new(404, "not_found", "Projet introuvable.")
}

fn parse_id(id: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(id).map_err(|_| not_found())
}

fn store_error(context: &str, e: StoreError) -> ApiError {
    match e {
        StoreError::NameTaken => {
            ApiError::new(409, "name_taken", "Ce nom de projet est déjà utilisé.")
        }
        StoreError::NotFound => not_found(),
        StoreError::Db(e) => internal(context, e),
    }
}

async fn begin(state: &AppState) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, ApiError> {
    state
        .db
        .begin()
        .await
        .map_err(|e| internal("transaction des projets", e))
}

async fn audit(
    conn: &mut PgConnection,
    actor: Uuid,
    action: &str,
    project: Uuid,
    name: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) VALUES ($1, $2, $3, 'project', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(json!({ "project_id": project, "name": name }))
    .execute(conn)
    .await
    .map_err(|e| internal("audit des projets", e))?;
    Ok(())
}

fn valid_draft(name: String, source: Source, build: Option<Build>) -> Result<Draft, ApiError> {
    validate::project_name(&name).map_err(invalid)?;
    let source = validate::source(source).map_err(invalid)?;
    match (&source, &build) {
        (Source::Git(_), None) => return Err(invalid("Choisissez une méthode de build.")),
        (Source::Image(_), Some(_)) => {
            return Err(invalid("Une image ne se construit pas : retirez le build."));
        }
        (Source::Git(_), Some(b)) => validate::build(b).map_err(invalid)?,
        (Source::Image(_), None) => {}
    }
    Ok(Draft {
        name,
        source,
        build,
    })
}

/// `GET /api/projects`
async fn list(
    State(state): State<AppState>,
    _auth: Require<res::Projects, lvl::Read>,
) -> Result<Response, ApiError> {
    let projects = store::list(&state.db, &state.agents)
        .await
        .map_err(|e| internal("liste des projets", e))?;
    Ok(Json(projects).into_response())
}

/// Port interne et variables de la creation : port 1 a 65535, au plus
/// [`MAX_NEW_VARIABLES`] cles valides et distinctes, valeur obligatoire pour
/// un secret (aucune valeur dans les messages).
fn valid_extras(port: Option<u16>, variables: &[NewProjectVariable]) -> Result<(), ApiError> {
    if port == Some(0) {
        return Err(invalid("Port interne invalide (1 à 65535)."));
    }
    if variables.len() > MAX_NEW_VARIABLES {
        return Err(invalid(&format!(
            "{MAX_NEW_VARIABLES} variables au plus à la création."
        )));
    }
    let mut seen = HashSet::new();
    for v in variables {
        if !vars::valid_key(&v.key) {
            return Err(var_error(vars::invalid_key(&v.key)));
        }
        if !seen.insert(v.key.as_str()) {
            return Err(invalid(&format!("Variable {} en double.", v.key)));
        }
        match v.mode {
            VariableMode::Generate => valid_generated(v)?,
            VariableMode::Provide | VariableMode::Default => {
                if v.generate.is_some() {
                    return Err(invalid(&format!(
                        "Format de génération donné pour {} sans le mode « generate ».",
                        v.key
                    )));
                }
                if v.secret && v.value.is_empty() {
                    return Err(invalid(&format!(
                        "Valeur requise pour le secret {}.",
                        v.key
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Variable a generer : format borne, aucune valeur envoyee par le client,
/// secrete, et jamais la cle d'un service externe (Ciphera ne l'invente
/// pas, quel que soit le mode choisi dans l'assistant).
fn valid_generated(v: &NewProjectVariable) -> Result<(), ApiError> {
    let key = &v.key;
    let Some(spec) = v.generate else {
        return Err(invalid(&format!("Format à générer manquant pour {key}.")));
    };
    secret_gen::check(spec).map_err(|m| invalid(&format!("{key} : {m}")))?;
    if !v.value.is_empty() {
        return Err(invalid(&format!(
            "Valeur envoyée pour {key} : Ciphera génère lui-même cette valeur, n'en envoyez pas."
        )));
    }
    if !v.secret {
        return Err(invalid(&format!(
            "Une valeur générée est toujours secrète : {key} doit être marquée secrète."
        )));
    }
    if secret_gen::third_party(key).is_some() {
        return Err(invalid(&format!(
            "{key} est la clé d'un service externe ou une valeur que Ciphera ne peut pas inventer : saisissez-la."
        )));
    }
    Ok(())
}

/// Arguments de build secrets confirmes a la creation : source Compose, au
/// plus [`build_args::MAX_CONFIRMATIONS`] couples valides et distincts.
fn valid_confirmations(
    build: Option<&Build>,
    args: &[NewBuildArgConfirmation],
) -> Result<(), ApiError> {
    if args.is_empty() {
        return Ok(());
    }
    if !matches!(build, Some(Build::Compose { .. })) {
        return Err(invalid(
            "Arguments de build à figer : projet construit avec Compose seulement.",
        ));
    }
    if args.len() > build_args::MAX_CONFIRMATIONS {
        return Err(invalid(&format!(
            "{} arguments de build confirmés au plus.",
            build_args::MAX_CONFIRMATIONS
        )));
    }
    let mut seen = HashSet::new();
    for c in args {
        build_args::check_name(&c.arg).map_err(|m| invalid(&m))?;
        build_args::check_variable(&c.variable).map_err(|m| invalid(&m))?;
        if !seen.insert((c.arg.as_str(), c.variable.as_str())) {
            return Err(invalid(&format!(
                "Argument de build {} pour {} en double.",
                c.arg, c.variable
            )));
        }
    }
    Ok(())
}

/// Ecrit les confirmations de l'environnement `production` du projet cree,
/// dans la transaction de la creation (auditees, sans valeur).
async fn write_confirmations(
    state: &AppState,
    tx: &mut PgConnection,
    actor: Uuid,
    project: Uuid,
    args: &[NewBuildArgConfirmation],
) -> Result<(), ApiError> {
    let environment = vars::environment(tx, project, PRODUCTION)
        .await
        .map_err(|e| internal("environnement du projet", e))?
        .ok_or_else(not_found)?;
    let now = state.clock.unix_secs();
    for c in args {
        build_args::confirm(tx, environment, &c.arg, &c.variable, actor, now)
            .await
            .map_err(|e| internal("arguments de build", e))?;
        sqlx::query(
            "INSERT INTO audit_events (id, actor_id, action, target, detail) \
             VALUES ($1, $2, 'build_arg.confirm', 'build_arg', $3)",
        )
        .bind(Uuid::new_v4())
        .bind(actor)
        .bind(json!({
            "project_id": project,
            "environment": PRODUCTION,
            "arg": c.arg,
            "variable": c.variable,
        }))
        .execute(&mut *tx)
        .await
        .map_err(|e| internal("audit des arguments de build", e))?;
    }
    Ok(())
}

fn var_error(e: VarError) -> ApiError {
    match e {
        VarError::Invalid(m) => invalid(&m),
        other => internal("variables du projet", other),
    }
}

/// Ecrit les variables de l'environnement `production` du projet cree, dans
/// la transaction de la creation (plafonds verifies, audit sans valeur).
/// `generate` : valeur tiree ici (CSPRNG), enregistree en secret, jamais
/// renvoyee ni journalisee ; `default` vide : rien n'est ecrit ; `provide`
/// vide : variable creee vide (comportement d'avant C9).
async fn write_variables(
    state: &AppState,
    tx: &mut PgConnection,
    actor: Uuid,
    project: Uuid,
    variables: &[NewProjectVariable],
) -> Result<(), ApiError> {
    let environment = vars::environment(tx, project, PRODUCTION)
        .await
        .map_err(|e| internal("environnement du projet", e))?
        .ok_or_else(not_found)?;
    vars::lock_environment(tx, environment)
        .await
        .map_err(|e| internal("verrou de l'environnement", e))?;
    let now = state.clock.unix_secs();
    let mut keys: Vec<&str> = Vec::new();
    let mut generated: Vec<&str> = Vec::new();
    for v in variables {
        let drawn: Zeroizing<String>;
        let value = match (v.mode, v.generate) {
            (VariableMode::Generate, Some(spec)) => {
                drawn = secret_gen::generate(spec)
                    .map_err(|e| internal("generation d'un secret", e))?;
                generated.push(&v.key);
                drawn.as_str()
            }
            // Deja refuse par `valid_extras`.
            (VariableMode::Generate, None) => return Err(invalid("Format à générer manquant.")),
            // `default` sans valeur : rien a ecrire. Une `provide` vide (non
            // secrete, voir `valid_extras`) est creee vide, comme avant C9 :
            // Compose distingue « vide » de « non definie » (`${X?}`).
            (VariableMode::Default, _) if v.value.is_empty() => continue,
            _ => v.value.as_str(),
        };
        vars::put(
            tx,
            &state.secrets,
            environment,
            &v.key,
            None,
            Wanted {
                value: Some(value),
                secret: v.secret || v.mode == VariableMode::Generate,
            },
            actor,
            now,
        )
        .await
        .map_err(var_error)?;
        keys.push(&v.key);
    }
    if keys.is_empty() {
        return Ok(());
    }
    vars::check_caps(
        tx,
        &state.secrets,
        project,
        &[(environment, PRODUCTION.to_string())],
    )
    .await
    .map_err(var_error)?;
    vars::touch(tx, environment, now)
        .await
        .map_err(|e| internal("environnement des variables", e))?;
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, 'variable.bulk', 'project_variable', $3)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(json!({
        "project_id": project,
        "environment": PRODUCTION,
        "changed": keys,
        "removed": [],
        // Noms seulement : les valeurs generees ne sortent jamais.
        "generated": generated,
    }))
    .execute(&mut *tx)
    .await
    .map_err(|e| internal("audit des variables", e))?;
    Ok(())
}

/// `POST /api/projects`
async fn create(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    body: Result<Json<NewProject>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(input) = body.map_err(|_| invalid("Requête invalide."))?;
    valid_extras(input.internal_port, &input.variables)?;
    valid_confirmations(input.build.as_ref(), &input.build_arg_confirmations)?;
    // Variables et confirmations ecrites avec le projet : droit d'ecriture
    // des variables aussi.
    if (!input.variables.is_empty() || !input.build_arg_confirmations.is_empty())
        && !allowed(auth.role, Resource::Variables, Level::Write)
    {
        return Err(forbidden());
    }
    // Bases attendues (D11) : droits des bases et des variables, rien n'est
    // cree sans eux.
    if !input.databases.is_empty() && !super::databases::may_auto_create(auth.role) {
        return Err(super::databases::databases_forbidden());
    }
    let taken: Vec<&str> = input.variables.iter().map(|v| v.key.as_str()).collect();
    let auto = super::databases::auto_plan(&input.databases, &taken)?;
    let draft = valid_draft(input.name, input.source, input.build)?;
    let server = input
        .server_id
        .as_deref()
        .map(super::environments::parse_server)
        .transpose()?;
    let link = match &draft.source {
        Source::Git(git) => resolve_link(&state, &git.repository).await?,
        Source::Image(_) => RepoLink::default(),
    };
    let mut tx = begin(&state).await?;
    // Serveur choisi pour la production : ni revoque ni en drainage (D2),
    // verrouille jusqu'a la fin de la transaction.
    if let Some(server) = server {
        environments::check_placeable(&mut tx, server)
            .await
            .map_err(|e| internal("serveur de placement", e))?
            .map_err(super::environments::server_refusal)?;
    }
    let id = store::create(&mut tx, &draft, auth.user.id, link, server)
        .await
        .map_err(|e| store_error("creation du projet", e))?;
    audit(&mut tx, auth.user.id, "project.create", id, &draft.name).await?;
    if let Some(port) = input.internal_port {
        sqlx::query(
            "UPDATE services SET internal_port = $2 \
             WHERE environment_id IN (SELECT id FROM environments WHERE project_id = $1)",
        )
        .bind(id)
        .bind(i32::from(port))
        .execute(&mut *tx)
        .await
        .map_err(|e| internal("port du service", e))?;
    }
    if !input.variables.is_empty() {
        write_variables(&state, &mut tx, auth.user.id, id, &input.variables).await?;
    }
    if !input.build_arg_confirmations.is_empty() {
        write_confirmations(
            &state,
            &mut tx,
            auth.user.id,
            id,
            &input.build_arg_confirmations,
        )
        .await?;
    }
    // Domaine genere `<projet>.<ip>.sslip.io` de la production, avec l'IP
    // de son serveur (desactivable).
    let production = crate::domain::domains::environment_id(&mut tx, id, store::PRODUCTION)
        .await
        .map_err(|e| internal("environnement de production", e))?
        .ok_or_else(not_found)?;
    crate::domain::domains::ensure_generated(&mut tx, &state.cfg, production, true)
        .await
        .map_err(|e| internal("domaine genere", e))?;
    // Bases creees et reliees a la production dans la meme transaction : un
    // refus (agent trop ancien, serveur...) annule tout le projet.
    let databases = super::databases::create_auto(
        &state,
        &mut tx,
        auth.user.id,
        id,
        &draft.name,
        production,
        store::PRODUCTION,
        &auto,
    )
    .await?;
    let project = store::get(&mut tx, &state.agents, id)
        .await
        .map_err(|e| internal("lecture du projet", e))?
        .ok_or_else(not_found)?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction des projets", e))?;
    if !input.variables.is_empty() || !databases.is_empty() {
        state.logs.invalidate(id);
    }
    let ids: Vec<Uuid> = databases.iter().map(|(id, _)| *id).collect();
    super::databases::push_created(&state, &ids).await;
    let created = ProjectCreated {
        project,
        databases: databases.into_iter().map(|(_, v)| v).collect(),
    };
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

/// `GET /api/projects/{id}`
async fn detail(
    State(state): State<AppState>,
    _auth: Require<res::Projects, lvl::Read>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(|e| internal("connexion a la base", e))?;
    let project = store::get(&mut conn, &state.agents, id)
        .await
        .map_err(|e| internal("lecture du projet", e))?
        .ok_or_else(not_found)?;
    Ok(Json(project).into_response())
}

/// `PATCH /api/projects/{id}`
async fn update(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Write>,
    Path(id): Path<String>,
    body: Result<Json<UpdateProject>, JsonRejection>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let Json(input) = body.map_err(|_| invalid("Requête invalide."))?;
    if input.name.is_none() && input.branch.is_none() && input.build.is_none() {
        return Err(invalid("Aucune modification demandée."));
    }
    let mut tx = begin(&state).await?;
    let (old_name, mut source, mut build) = store::lock(&mut tx, id)
        .await
        .map_err(|e| internal("lecture du projet", e))?
        .ok_or_else(not_found)?;
    if let Some(new_branch) = input.branch {
        match &mut source {
            Source::Git(git) => {
                // D4 : jamais la branche d'un autre environnement (projet
                // verrouille par `store::lock`).
                if new_branch != git.branch
                    && environments::branch_taken(&mut tx, id, &new_branch)
                        .await
                        .map_err(|e| internal("branches du projet", e))?
                {
                    return Err(super::environments::branch_in_use());
                }
                git.branch = new_branch;
            }
            Source::Image(_) => return Err(invalid("Une image n'a pas de branche.")),
        }
    }
    if let Some(new_build) = input.build {
        if matches!(source, Source::Image(_)) {
            return Err(invalid("Une image ne se construit pas."));
        }
        build = Some(new_build);
    }
    let name = input.name.unwrap_or_else(|| old_name.clone());
    let draft = valid_draft(name, source, build)?;
    store::update(&mut tx, id, &draft)
        .await
        .map_err(|e| store_error("modification du projet", e))?;
    audit(&mut tx, auth.user.id, "project.update", id, &draft.name).await?;
    // Renomme : le domaine genere suit le nom.
    let renamed = draft.name != old_name;
    let stale = if renamed {
        crate::domain::domains::regenerate(&mut tx, &state.cfg, id)
            .await
            .map_err(|e| internal("domaine genere", e))?
    } else {
        Vec::new()
    };
    let project = store::get(&mut tx, &state.agents, id)
        .await
        .map_err(|e| internal("lecture du projet", e))?
        .ok_or_else(not_found)?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction des projets", e))?;
    if renamed {
        crate::domain::domains::remove_certificates(&state, &stale);
        crate::domain::domains::push_routes(&state).await;
    }
    Ok(Json(project).into_response())
}

/// Parametres de `DELETE /api/projects/{id}`.
#[derive(Deserialize)]
struct RemoveParams {
    /// Volumes Compose du projet supprimes aussi (faux par defaut).
    #[serde(default)]
    purge_volumes: bool,
}

/// `DELETE /api/projects/{id}[?purge_volumes=true]` : conteneurs retires des
/// agents, puis cascade.
async fn remove(
    State(state): State<AppState>,
    auth: Require<res::Projects, lvl::Admin>,
    Path(id): Path<String>,
    params: Result<Query<RemoveParams>, axum::extract::rejection::QueryRejection>,
) -> Result<Response, ApiError> {
    let id = parse_id(&id)?;
    let Query(params) = params.map_err(|_| invalid("Paramètre purge_volumes invalide."))?;
    match delete_project(&state, auth.user.id, id, false, params.purge_volumes, true).await? {
        Removal::NotFound => Err(not_found()),
        // Jamais renvoye sans `require_agents`.
        Removal::AgentUnreachable(_) => Err(internal("suppression du projet", "agent")),
        Removal::Deleted(hosts) => {
            // Domaines du projet supprimes en cascade : routes et certificats
            // retires.
            crate::domain::domains::push_routes(&state).await;
            crate::domain::domains::remove_certificates(&state, &hosts);
            Ok(StatusCode::NO_CONTENT.into_response())
        }
    }
}

/// Issue de [`delete_project`].
pub(crate) enum Removal {
    /// Supprime ; hotes de ses domaines (certificats a effacer, table des
    /// routes a renvoyer par l'appelant).
    Deleted(Vec<String>),
    NotFound,
    /// `require_agents` : un agent qui porte ses conteneurs est injoignable ;
    /// rien n'est supprime (serveurs en cause).
    AgentUnreachable(Vec<Uuid>),
}

/// Supprime un projet : ordres `RemoveDeployment` aux agents, puis cascade en
/// base, retrait du projet inscrit pour chaque serveur (`RemoveProject`,
/// volumes avec `purge_volumes`) et audit, dans une transaction ; les ordres
/// `RemoveProject` partent apres elle. Sans `require_agents`, un agent absent
/// est seulement journalise (il recoit `RemoveProject` a sa reconnexion) ;
/// avec, le projet est garde tant qu'un ordre ne peut pas partir.
/// `push_unlinked` : l'etat voulu, sans lien, part aux bases liees ; faux a
/// la suppression de l'organisation, qui supprime ensuite ces bases (aucun
/// `EnsureDatabase` pour une base qui va etre retiree, revue Q09, I1).
pub(crate) async fn delete_project(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    require_agents: bool,
    purge_volumes: bool,
    push_unlinked: bool,
) -> Result<Removal, ApiError> {
    let mut tx = begin(state).await?;
    let Some((name, _, _)) = store::lock(&mut tx, id)
        .await
        .map_err(|e| internal("lecture du projet", e))?
    else {
        return Ok(Removal::NotFound);
    };
    if require_agents {
        let offline = orchestrator::unreachable_servers(state, id)
            .await
            .map_err(|e| internal("serveurs du projet", e))?;
        if !offline.is_empty() {
            return Ok(Removal::AgentUnreachable(offline));
        }
    }
    // Conteneurs et images du projet retires des agents avant la cascade
    // (au mieux : un agent absent est journalise).
    let sent = orchestrator::remove_project_resources(state, id).await;
    if require_agents && !sent {
        return Ok(Removal::AgentUnreachable(Vec::new()));
    }
    // Domaines du projet (supprimes en cascade) : certificats a effacer.
    let hosts: Vec<String> = sqlx::query_scalar("SELECT host FROM domains WHERE project_id = $1")
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| internal("domaines du projet", e))?;
    // Bases liees aux environnements du projet, relevees avant la cascade
    // qui emporte les liens : elles restent (« non liees », D10) et leur etat
    // voulu, sans lien, part apres la validation (C1, D9). Les lignes des
    // environnements sont verrouillees d'abord (`link` les prend aussi) : un
    // lien en cours est valide avant la lecture, ou refuse ensuite
    // (environnement introuvable), jamais efface sans envoi (revue Q12, M1).
    let environments: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM environments WHERE project_id = $1 ORDER BY id FOR UPDATE",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| internal("environnements du projet", e))?;
    let linked = crate::domain::databases::ops::linked_to(&mut tx, &environments)
        .await
        .map_err(|e| internal("bases liees au projet", e))?;
    store::delete(&mut tx, id)
        .await
        .map_err(|e| store_error("suppression du projet", e))?;
    orchestrator::queue_project_removal(&mut tx, id, purge_volumes)
        .await
        .map_err(|e| internal("retrait du projet", e))?;
    audit(&mut tx, actor, "project.delete", id, &name).await?;
    tx.commit()
        .await
        .map_err(|e| internal("transaction des projets", e))?;
    orchestrator::send_project_removals(state, id).await;
    if push_unlinked {
        crate::domain::databases::ops::push_unlinked(state, &linked).await;
    }
    Ok(Removal::Deleted(hosts))
}
