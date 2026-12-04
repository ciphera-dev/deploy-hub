//! Parametres v0.1 (Parametres : Admin requis ; proprietaire seulement pour
//! la zone de danger) :
//! - `GET|PATCH /api/settings/general` : nom, identifiant, fuseau, langue,
//!   interrupteur de la verification des nouvelles versions (`update_check`,
//!   active par defaut ; `CIPHERA_UPDATE_CHECK=0` reste prioritaire, voir
//!   [`super::update`]) ;
//! - `GET|PATCH /api/settings/deployments` : deploiement automatique des
//!   nouveaux projets, retention (fixe : 5) ;
//! - `GET|PATCH /api/settings/security` : 2FA obligatoire (appliquee aussi
//!   aux sessions deja ouvertes : celles des comptes sans second facteur
//!   passent en enrolement obligatoire) et liste d'IP autorisees (voir
//!   [`super::ip_allowlist`]). Une liste qui exclut l'adresse de la requete
//!   est refusee. Desactiver la 2FA imposee et modifier la liste d'IP sont
//!   reserves au proprietaire, avec son mot de passe ;
//! - `GET /api/settings/danger` : ce que la suppression effacerait.
//!
//! Notifications : [`super::notifications`] ; domaine du panneau :
//! [`super::panel_domain`]. Ecritures sous CSRF (couche du routeur), auditees.

use api_types::settings::{
    DEPLOY_RETENTION, DangerZone, DeploySettings, GeneralSettings, OrgSecurity,
    UpdateDeploySettings, UpdateGeneralSettings, UpdateOrgSecurity,
};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use shared::error::ApiError;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::internal;
use crate::auth::rate_limit;
use crate::authz::{Require, Role, forbidden, lvl, res};
use crate::http::client_ip::ClientIp;
use crate::http::ip_allowlist::{self, IpNet};
use crate::http::me::{Reauth, reauthenticate, valid_timezone};
use crate::http::setup::validate_slug;
use crate::state::AppState;

const MAX_BODY: usize = 16 * 1024;
const MAX_NAME_CHARS: usize = 100;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/settings/general", get(general).patch(update_general))
        .route(
            "/api/settings/deployments",
            get(deployments).patch(update_deployments),
        )
        .route(
            "/api/settings/security",
            get(security).patch(update_security),
        )
        .route("/api/settings/danger", get(danger))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

pub(crate) type Admin = Require<res::Settings, lvl::Admin>;

/// Zone de danger et domaine du panneau : proprietaire seulement
/// (l'administrateur a aussi `Settings/Admin`).
pub(crate) fn owner_only(auth: &Admin) -> Result<Uuid, ApiError> {
    if auth.role == Role::Owner {
        Ok(auth.user.id)
    } else {
        Err(forbidden())
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(422, "validation_failed", message)
}

/// Nom de l'organisation (Parametres › General et fenetre « Modifier
/// l'espace ») : espaces de bord retires, 1 a 100 caracteres, aucun
/// caractere de controle ni caractere invisible ou de direction (le nom est
/// affiche a tous les membres : pas d'usurpation visuelle).
pub(crate) fn org_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(|c| c.is_control() || invisible(c))
    {
        return Err(invalid(
            "Nom de l'organisation : 1 à 100 caractères visibles.",
        ));
    }
    Ok(name.to_string())
}

/// Caracteres invisibles ou de direction : zero-largeur (U+200B-200D),
/// controles bidi (U+202A-202E, U+2066-2069), separateurs de ligne et de
/// paragraphe (U+2028-2029), BOM (U+FEFF).
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200D}'
            | '\u{2028}'..='\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn db(context: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| internal(context, e)
}

pub(crate) fn not_configured() -> ApiError {
    ApiError::new(404, "not_found", "Instance non configurée.")
}

pub(crate) async fn audit(
    conn: &mut PgConnection,
    actor: Option<Uuid>,
    action: &str,
    detail: Value,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) VALUES ($1, $2, $3, 'settings', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(detail)
    .execute(conn)
    .await
    .map(|_| ())
    .map_err(db("audit des parametres"))
}

fn body<T>(input: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    input
        .map(|Json(v)| v)
        .map_err(|_| invalid("Requête invalide."))
}

/// `env_allows` : `CIPHERA_UPDATE_CHECK` n'est pas a `0`.
async fn load_general(
    conn: &mut PgConnection,
    env_allows: bool,
) -> Result<GeneralSettings, ApiError> {
    type Row = (
        Uuid,
        String,
        Option<String>,
        String,
        String,
        bool,
        bool,
        i64,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT id, name, slug, timezone, language, mfa_required, update_check, \
                (SELECT count(*) FROM users) \
         FROM instance LIMIT 1",
    )
    .fetch_optional(conn)
    .await
    .map_err(db("lecture des parametres"))?;
    let (id, name, slug, timezone, language, mfa_required, update_check, members) =
        row.ok_or_else(not_configured)?;
    Ok(GeneralSettings {
        id: id.to_string(),
        name,
        slug,
        timezone,
        language,
        members,
        mfa_required,
        update_check,
        update_check_env_off: !env_allows,
    })
}

/// `GET /api/settings/general`
async fn general(State(state): State<AppState>, _auth: Admin) -> Result<Response, ApiError> {
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(db("connexion a la base"))?;
    Ok(Json(load_general(&mut conn, state.cfg.update_check).await?).into_response())
}

/// `PATCH /api/settings/general`
async fn update_general(
    State(state): State<AppState>,
    auth: Admin,
    input: Result<Json<UpdateGeneralSettings>, JsonRejection>,
) -> Result<Response, ApiError> {
    let input = body(input)?;
    let name = input.name.as_deref().map(org_name).transpose()?;
    if input.slug.as_deref().is_some_and(|s| !validate_slug(s)) {
        return Err(invalid(
            "Identifiant : lettres minuscules, chiffres et tirets (50 caractères au plus).",
        ));
    }
    if input
        .timezone
        .as_deref()
        .is_some_and(|tz| !valid_timezone(tz))
    {
        return Err(invalid("Fuseau horaire inconnu."));
    }
    if input
        .language
        .as_deref()
        .is_some_and(|l| !matches!(l, "fr" | "en"))
    {
        return Err(invalid("Langue : fr ou en."));
    }
    let mut changed = Vec::new();
    for (field, set) in [
        ("name", name.is_some()),
        ("slug", input.slug.is_some()),
        ("timezone", input.timezone.is_some()),
        ("language", input.language.is_some()),
        ("update_check", input.update_check.is_some()),
    ] {
        if set {
            changed.push(field);
        }
    }
    let mut tx = state.db.begin().await.map_err(db("transaction"))?;
    let updated = sqlx::query(
        "UPDATE instance SET name = coalesce($1, name), slug = coalesce($2, slug), \
         timezone = coalesce($3, timezone), language = coalesce($4, language), \
         update_check = coalesce($5, update_check)",
    )
    .bind(&name)
    .bind(&input.slug)
    .bind(&input.timezone)
    .bind(&input.language)
    .bind(input.update_check)
    .execute(&mut *tx)
    .await
    .map_err(db("modification des parametres"))?
    .rows_affected();
    if updated == 0 {
        return Err(not_configured());
    }
    audit(
        &mut tx,
        Some(auth.user.id),
        "settings.general.update",
        json!({ "fields": changed, "update_check": input.update_check }),
    )
    .await?;
    let body = load_general(&mut tx, state.cfg.update_check).await?;
    tx.commit().await.map_err(db("transaction"))?;
    // Interrupteur modifie : la version gardee en memoire est oubliee (coupee,
    // elle n'est plus rendue ; rallumee, elle est relue).
    if input.update_check.is_some() {
        state.releases.clear();
    }
    Ok(Json(body).into_response())
}

async fn load_deployments(conn: &mut PgConnection) -> Result<DeploySettings, ApiError> {
    let auto: Option<bool> = sqlx::query_scalar("SELECT deploy_auto FROM instance LIMIT 1")
        .fetch_optional(conn)
        .await
        .map_err(db("lecture des parametres"))?;
    Ok(DeploySettings {
        auto: auto.ok_or_else(not_configured)?,
        retention: DEPLOY_RETENTION,
    })
}

/// `GET /api/settings/deployments`
async fn deployments(State(state): State<AppState>, _auth: Admin) -> Result<Response, ApiError> {
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(db("connexion a la base"))?;
    Ok(Json(load_deployments(&mut conn).await?).into_response())
}

/// `PATCH /api/settings/deployments`
async fn update_deployments(
    State(state): State<AppState>,
    auth: Admin,
    input: Result<Json<UpdateDeploySettings>, JsonRejection>,
) -> Result<Response, ApiError> {
    let input = body(input)?;
    let mut tx = state.db.begin().await.map_err(db("transaction"))?;
    if let Some(auto) = input.auto {
        let updated = sqlx::query("UPDATE instance SET deploy_auto = $1")
            .bind(auto)
            .execute(&mut *tx)
            .await
            .map_err(db("modification des parametres"))?
            .rows_affected();
        if updated == 0 {
            return Err(not_configured());
        }
        audit(
            &mut tx,
            Some(auth.user.id),
            "settings.deployments.update",
            json!({ "auto": auto }),
        )
        .await?;
    }
    let body = load_deployments(&mut tx).await?;
    tx.commit().await.map_err(db("transaction"))?;
    Ok(Json(body).into_response())
}

async fn load_security(
    conn: &mut PgConnection,
    ip: &str,
    session: Uuid,
) -> Result<OrgSecurity, ApiError> {
    let row: Option<(bool, Vec<String>)> =
        sqlx::query_as("SELECT mfa_required, ip_allowlist FROM instance LIMIT 1")
            .fetch_optional(&mut *conn)
            .await
            .map_err(db("lecture des parametres"))?;
    let (mfa_required, ip_allowlist) = row.ok_or_else(not_configured)?;
    let self_enrollment_required: bool =
        sqlx::query_scalar("SELECT enrollment_required FROM sessions WHERE id = $1")
            .bind(session)
            .fetch_optional(conn)
            .await
            .map_err(db("lecture de la session"))?
            .unwrap_or(false);
    Ok(OrgSecurity {
        mfa_required,
        ip_allowlist,
        current_ip: ip.to_string(),
        self_enrollment_required,
    })
}

/// `GET /api/settings/security`
async fn security(
    State(state): State<AppState>,
    auth: Admin,
    ClientIp(ip): ClientIp,
) -> Result<Response, ApiError> {
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(db("connexion a la base"))?;
    Ok(
        Json(load_security(&mut conn, &ip.to_string(), auth.user.session.id).await?)
            .into_response(),
    )
}

/// Entrees validees, canoniques et sans doublon.
fn parse_allowlist(entries: &[String]) -> Result<Vec<IpNet>, ApiError> {
    if entries.len() > ip_allowlist::MAX_ENTRIES {
        return Err(invalid(format!(
            "{} adresses au plus.",
            ip_allowlist::MAX_ENTRIES
        )));
    }
    let mut list: Vec<IpNet> = Vec::with_capacity(entries.len());
    for entry in entries {
        let net = IpNet::parse(entry.trim()).ok_or_else(|| {
            let shown: String = entry.chars().take(64).filter(|c| !c.is_control()).collect();
            invalid(format!(
                "« {shown} » n'est pas une adresse IP ni un bloc CIDR (ex. 203.0.113.7 ou 198.51.100.0/24)."
            ))
        })?;
        if !list.contains(&net) {
            list.push(net);
        }
    }
    Ok(list)
}

/// `PATCH /api/settings/security`
async fn update_security(
    State(state): State<AppState>,
    auth: Admin,
    ClientIp(ip): ClientIp,
    input: Result<Json<UpdateOrgSecurity>, JsonRejection>,
) -> Result<Response, ApiError> {
    let input = body(input)?;
    let allowlist = input
        .ip_allowlist
        .as_deref()
        .map(parse_allowlist)
        .transpose()?;
    // Garde-fou : jamais de liste qui coupe l'acces de la requete en cours.
    if let Some(list) = &allowlist
        && !list.is_empty()
        && !list.iter().any(|net| net.contains(ip))
    {
        return Err(ApiError::new(
            422,
            "ip_allowlist_lockout",
            format!(
                "Cette liste exclut votre adresse actuelle ({ip}) : ajoutez-la pour ne pas perdre l'accès."
            ),
        ));
    }
    let stored: Option<Vec<String>> = allowlist
        .as_ref()
        .map(|l| l.iter().map(ToString::to_string).collect());

    // Desactiver la 2FA imposee ou modifier la liste d'IP : proprietaire,
    // mot de passe a l'appui. Imposer la 2FA reste ouvert a l'administrateur.
    let (was_required, current_list) = read_security(&state.db).await?;
    let needs_owner = |was: bool, list: &[String]| {
        (input.mfa_required == Some(false) && was) || stored.as_ref().is_some_and(|l| l != list)
    };
    let mut attempt = None;
    if needs_owner(was_required, &current_list) {
        owner_only(&auth)?;
        let Some(password) = input.current_password.filter(|p| !p.is_empty()) else {
            return Err(ApiError::new(
                401,
                "invalid_credentials",
                "Saisissez votre mot de passe actuel pour modifier ce réglage.",
            ));
        };
        match reauthenticate(
            &state,
            &auth.user,
            &ip.to_string(),
            password,
            "settings.security.update.failure",
        )
        .await?
        {
            Reauth::Verified(id, _) => attempt = Some(id),
            Reauth::Limited(response) => return Ok(response),
        }
    }

    let mut tx = state.db.begin().await.map_err(db("transaction"))?;
    // Etat relu sous verrou : une modification concurrente ne contourne pas
    // la reserve au proprietaire.
    let (was_required, current_list): (bool, Vec<String>) =
        sqlx::query_as("SELECT mfa_required, ip_allowlist FROM instance LIMIT 1 FOR UPDATE")
            .fetch_optional(&mut *tx)
            .await
            .map_err(db("lecture des parametres"))?
            .ok_or_else(not_configured)?;
    if attempt.is_none() && needs_owner(was_required, &current_list) {
        return Err(ApiError::new(
            409,
            "conflict",
            "Les paramètres ont changé entre-temps : réessayez.",
        ));
    }
    if let Some(id) = attempt {
        rate_limit::mark_mfa_success(&mut tx, id)
            .await
            .map_err(db("enregistrement de la tentative"))?;
    }
    sqlx::query(
        "UPDATE instance SET mfa_required = coalesce($1, mfa_required), \
         ip_allowlist = coalesce($2, ip_allowlist)",
    )
    .bind(input.mfa_required)
    .bind(&stored)
    .execute(&mut *tx)
    .await
    .map_err(db("modification des parametres"))?;
    // 2FA imposee : les sessions ouvertes des comptes sans TOTP confirmee ni
    // passkey (meme definition que `factors::read`) passent en enrolement.
    let forced = if input.mfa_required == Some(true) && !was_required {
        sqlx::query(
            "UPDATE sessions SET enrollment_required = true \
             WHERE NOT mfa_pending AND NOT enrollment_required AND user_id IN ( \
               SELECT u.id FROM users u \
               WHERE NOT EXISTS (SELECT 1 FROM user_totp t \
                                 WHERE t.user_id = u.id AND t.confirmed_at IS NOT NULL) \
                 AND NOT EXISTS (SELECT 1 FROM webauthn_credentials w WHERE w.user_id = u.id))",
        )
        .execute(&mut *tx)
        .await
        .map_err(db("sessions a enroler"))?
        .rows_affected()
    } else {
        0
    };
    audit(
        &mut tx,
        Some(auth.user.id),
        "settings.security.update",
        json!({
            "ip": ip.to_string(),
            "mfa_required": input.mfa_required,
            "ip_allowlist": &stored,
            "sessions_to_enroll": forced,
        }),
    )
    .await?;
    let body = load_security(&mut tx, &ip.to_string(), auth.user.session.id).await?;
    tx.commit().await.map_err(db("transaction"))?;
    if let Some(list) = allowlist {
        state.ip_allowlist.set(state.clock.unix_secs(), list);
    }
    if stored.is_some() || forced > 0 {
        state.access.notify();
    }
    Ok(Json(body).into_response())
}

async fn read_security(db: &sqlx::PgPool) -> Result<(bool, Vec<String>), ApiError> {
    sqlx::query_as("SELECT mfa_required, ip_allowlist FROM instance LIMIT 1")
        .fetch_optional(db)
        .await
        .map_err(self::db("lecture des parametres"))?
        .ok_or_else(not_configured)
}

/// `GET /api/settings/danger`
async fn danger(State(state): State<AppState>, auth: Admin) -> Result<Response, ApiError> {
    owner_only(&auth)?;
    let row: Option<(String, i64, i64, Option<String>)> = sqlx::query_as(
        "SELECT name, (SELECT count(*) FROM projects), (SELECT count(*) FROM users), \
                (SELECT name FROM github_app) \
         FROM instance LIMIT 1",
    )
    .fetch_optional(&state.db)
    .await
    .map_err(db("lecture de la zone de danger"))?;
    let (name, projects, members, github_app) = row.ok_or_else(not_configured)?;
    Ok(Json(DangerZone {
        name,
        projects,
        members,
        github_app,
    })
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_name_refuses_invisible_and_direction_characters() {
        assert_eq!(org_name("  Ciphera  ").unwrap(), "Ciphera");
        assert_eq!(org_name("Équipe café").unwrap(), "Équipe café");
        for c in [
            '\u{200B}', '\u{200C}', '\u{200D}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{FEFF}', '\u{2028}',
            '\u{2029}', '\u{0007}', '\n',
        ] {
            assert!(
                org_name(&format!("Cip{c}hera")).is_err(),
                "U+{:04X}",
                c as u32
            );
        }
        assert!(org_name("").is_err());
        assert!(org_name(&"é".repeat(101)).is_err());
        assert!(org_name(&"é".repeat(100)).is_ok());
    }
}
