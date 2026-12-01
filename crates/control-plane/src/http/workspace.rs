//! Espace de travail (fenetre « Modifier l'espace » et menu « Espaces ») :
//! - `GET /api/workspace` : tout membre (session complete) ;
//! - `PATCH /api/workspace` : nom, couleur d'avatar, couleurs du dashboard ;
//!   administrateur ou proprietaire (`Require<Settings, Admin>`, comme
//!   Parametres › General qui modifie deja le nom) ;
//! - `GET /api/workspace/avatar` : tout membre ; PNG re-encode, type fixe,
//!   `nosniff`, `inline`, cache prive, ETag ;
//! - `PUT|DELETE /api/workspace/avatar` : administrateur ou proprietaire.
//!
//! Une instance porte une seule organisation (table `instance`) : il n'y a
//! pas d'autre espace a lister ni a creer. Pas de re-authentification : ni
//! le nom ni l'apparence n'ouvrent d'acces (meme regle que
//! `PATCH /api/settings/general`). Ecritures sous CSRF (couche du
//! routeur) et auditees. Aucune route ne telecharge une image depuis une URL.

use std::sync::LazyLock;
use std::time::Instant;

use api_types::workspace::{
    AVATAR_COLORS, ThemePreset, UpdateWorkspace, Workspace, WorkspaceAvatarUpdated, WorkspaceTheme,
};
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use shared::error::ApiError;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::{CurrentUser, internal};
use crate::authz::{Level, Resource, Role, allowed};
use crate::avatar::{self, AvatarError, UploadLimiter};
use crate::http::client_ip::ClientIp;
use crate::http::me::requested_version;
use crate::http::settings::{Admin, audit, invalid, not_configured, org_name};
use crate::state::AppState;

const MAX_BODY: usize = 8 * 1024;

/// Envois d'avatar de l'espace a decoder, par compte.
static UPLOADS: LazyLock<UploadLimiter> = LazyLock::new(UploadLimiter::default);

pub fn routes() -> Router<AppState> {
    let json = Router::new()
        .route("/api/workspace", get(read).patch(update))
        .layer(DefaultBodyLimit::max(MAX_BODY));
    let avatar = Router::new()
        .route(
            "/api/workspace/avatar",
            get(get_avatar).put(put_avatar).delete(delete_avatar),
        )
        .layer(DefaultBodyLimit::max(avatar::WORKSPACE.max_bytes));
    json.merge(avatar)
}

fn db(context: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |e| internal(context, e)
}

fn avatar_url(version: i64) -> String {
    format!("/api/workspace/avatar?v={version}")
}

fn can_edit(role: &str) -> bool {
    Role::parse(role).is_some_and(|r| allowed(r, Resource::Settings, Level::Admin))
}

/// Theme accepte : prereglage de la liste fermee ; couleurs `#rrggbb` en
/// minuscules, exactement deux et seulement pour `custom`.
fn check_theme(theme: &WorkspaceTheme) -> Result<(), ApiError> {
    if theme.is_valid() {
        Ok(())
    } else {
        Err(invalid(
            "Couleurs du dashboard : un préréglage, ou « Personnalisé » avec deux couleurs #rrggbb.",
        ))
    }
}

type Row = (
    Uuid,
    String,
    Option<String>,
    i64,
    i16,
    String,
    Option<Vec<String>>,
    Option<i64>,
);

async fn load(conn: &mut PgConnection, role: &str) -> Result<Workspace, ApiError> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT i.id, i.name, i.slug, (SELECT count(*) FROM users), i.avatar_color, \
                i.theme_preset, i.theme_colors, \
                (SELECT (extract(epoch FROM a.updated_at) * 1000)::bigint \
                 FROM instance_avatar a WHERE a.instance_id = i.id) \
         FROM instance i LIMIT 1",
    )
    .fetch_optional(conn)
    .await
    .map_err(db("lecture de l'espace"))?;
    let (id, name, slug, members, color, preset, colors, avatar_version) =
        row.ok_or_else(not_configured)?;
    // Valeurs garanties par les contraintes de la table ; repli prudent sinon.
    let theme = WorkspaceTheme {
        preset: ThemePreset::parse(&preset).unwrap_or(ThemePreset::Default),
        colors,
    };
    let theme = if theme.is_valid() {
        theme
    } else {
        WorkspaceTheme {
            preset: ThemePreset::Default,
            colors: None,
        }
    };
    // `id` et `slug` : seulement pour qui peut modifier (comme
    // `GET /api/settings/general`) ; le nombre de membres reste visible.
    let editor = can_edit(role);
    Ok(Workspace {
        id: editor.then(|| id.to_string()),
        name,
        slug: slug.filter(|_| editor),
        members,
        avatar_color: u8::try_from(color)
            .ok()
            .filter(|c| *c < AVATAR_COLORS)
            .unwrap_or(0),
        avatar_url: avatar_version.map(avatar_url),
        theme,
        can_edit: editor,
    })
}

fn no_store(body: impl IntoResponse) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], body).into_response()
}

/// `GET /api/workspace`
async fn read(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    let mut conn = state
        .db
        .acquire()
        .await
        .map_err(db("connexion a la base"))?;
    Ok(no_store(Json(load(&mut conn, &user.role).await?)))
}

/// `PATCH /api/workspace`
async fn update(
    State(state): State<AppState>,
    auth: Admin,
    input: Result<Json<UpdateWorkspace>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(input) = input.map_err(|_| invalid("Requête invalide."))?;
    let name = input.name.as_deref().map(org_name).transpose()?;
    if input.avatar_color.is_some_and(|c| c >= AVATAR_COLORS) {
        return Err(invalid("Couleur de l'avatar : 0 à 3."));
    }
    if let Some(theme) = &input.theme {
        check_theme(theme)?;
    }
    let mut fields = Vec::new();
    for (field, set) in [
        ("name", name.is_some()),
        ("avatar_color", input.avatar_color.is_some()),
        ("theme", input.theme.is_some()),
    ] {
        if set {
            fields.push(field);
        }
    }
    let mut tx = state.db.begin().await.map_err(db("transaction"))?;
    let updated = sqlx::query(
        "UPDATE instance SET name = coalesce($1, name), \
         avatar_color = coalesce($2, avatar_color), \
         theme_preset = coalesce($3, theme_preset), \
         theme_colors = CASE WHEN $3::text IS NULL THEN theme_colors ELSE $4 END",
    )
    .bind(&name)
    .bind(input.avatar_color.map(i16::from))
    .bind(input.theme.as_ref().map(|t| t.preset.as_str()))
    .bind(input.theme.as_ref().and_then(|t| t.colors.clone()))
    .execute(&mut *tx)
    .await
    .map_err(db("modification de l'espace"))?
    .rows_affected();
    if updated == 0 {
        return Err(not_configured());
    }
    if !fields.is_empty() {
        audit(
            &mut tx,
            Some(auth.user.id),
            "workspace.update",
            json!({
                "fields": fields,
                "theme": input.theme.as_ref().map(|t| t.preset.as_str()),
            }),
        )
        .await?;
    }
    let body = load(&mut tx, &auth.user.role).await?;
    tx.commit().await.map_err(db("transaction"))?;
    Ok(no_store(Json(body)))
}

/// Valeur de l'ETag d'une version de l'avatar.
fn etag(version: i64) -> String {
    format!("\"ws-{version}\"")
}

/// `true` si `If-None-Match` designe `tag` (ou `*`).
fn not_modified(headers: &HeaderMap, tag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|v| v.trim().trim_start_matches("W/"))
        .any(|v| v == tag || v == "*")
}

/// `GET /api/workspace/avatar` : PNG re-encode, type fixe, `nosniff`,
/// `inline`, cache prive. L'URL versionnee (`?v=`) se garde en cache ; sans
/// version, revalidation par l'ETag.
async fn get_avatar(
    State(state): State<AppState>,
    _user: CurrentUser,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let missing = || ApiError::new(404, "not_found", "Aucun avatar.");
    let common = |version: i64| {
        let cache = if requested_version(&uri) == Some(version) {
            "private, max-age=31536000, immutable"
        } else {
            "private, no-cache"
        };
        [
            (header::CONTENT_TYPE, "image/png".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (header::CACHE_CONTROL, cache.to_string()),
            (header::CONTENT_DISPOSITION, "inline".to_string()),
            (header::ETAG, etag(version)),
        ]
    };
    // Version d'abord : un 304 ne lit pas l'image.
    let version: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM updated_at) * 1000)::bigint FROM instance_avatar LIMIT 1",
    )
    .fetch_optional(&state.db)
    .await
    .map_err(db("lecture de l'avatar de l'espace"))?
    .ok_or_else(missing)?;
    if not_modified(&headers, &etag(version)) {
        return Ok((StatusCode::NOT_MODIFIED, common(version)).into_response());
    }
    // Image et version relues ensemble (un envoi a pu passer entre-temps).
    let (png, version): (Vec<u8>, i64) = sqlx::query_as(
        "SELECT png, (extract(epoch FROM updated_at) * 1000)::bigint FROM instance_avatar LIMIT 1",
    )
    .fetch_optional(&state.db)
    .await
    .map_err(db("lecture de l'avatar de l'espace"))?
    .ok_or_else(missing)?;
    Ok((common(version), png).into_response())
}

/// `PUT /api/workspace/avatar` : corps brut, format lu dans les octets.
async fn put_avatar(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    auth: Admin,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let too_large = || ApiError::new(413, "payload_too_large", "L'image dépasse 512 Ko.");
    let bytes = body.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            too_large()
        } else {
            invalid("Requête invalide.")
        }
    })?;
    if bytes.len() > avatar::WORKSPACE.max_bytes {
        return Err(too_large());
    }
    let unsupported = || {
        ApiError::new(
            415,
            "unsupported_media_type",
            "Formats acceptés : PNG, JPEG ou WebP.",
        )
    };
    avatar::sniff(&bytes).map_err(|_| unsupported())?;
    let instance: Uuid = sqlx::query_scalar("SELECT id FROM instance LIMIT 1")
        .fetch_optional(&state.db)
        .await
        .map_err(db("lecture de l'instance"))?
        .ok_or_else(not_configured)?;
    if let Err(retry_after) = UPLOADS.admit(auth.user.id, Instant::now()) {
        let mut res = ApiError::new(
            429,
            "rate_limited",
            "Trop d'envois d'image. Réessayez dans une minute.",
        )
        .into_response();
        res.headers_mut()
            .insert(header::RETRY_AFTER, retry_after.into());
        return Ok(res);
    }
    let png = avatar::process_limited_with(avatar::SLOTS.clone(), bytes, avatar::WORKSPACE)
        .await
        .map_err(|e| internal("traitement de l'avatar de l'espace", e))?
        .map_err(|e| match e {
            AvatarError::Unsupported => unsupported(),
            AvatarError::Invalid => {
                invalid("Image illisible ou trop grande (1024 x 1024 au plus).")
            }
            AvatarError::Shape => invalid(avatar::SHAPE_MESSAGE),
        })?;

    let mut tx = state.db.begin().await.map_err(db("transaction"))?;
    let version: i64 = sqlx::query_scalar(
        "INSERT INTO instance_avatar (instance_id, png, updated_at) VALUES ($1, $2, clock_timestamp()) \
         ON CONFLICT (instance_id) DO UPDATE SET png = excluded.png, updated_at = excluded.updated_at \
         RETURNING (extract(epoch FROM updated_at) * 1000)::bigint",
    )
    .bind(instance)
    .bind(&png)
    .fetch_one(&mut *tx)
    .await
    .map_err(db("enregistrement de l'avatar de l'espace"))?;
    audit(
        &mut tx,
        Some(auth.user.id),
        "workspace.avatar.updated",
        json!({ "ip": ip.to_string() }),
    )
    .await?;
    tx.commit().await.map_err(db("transaction"))?;
    Ok(no_store(Json(WorkspaceAvatarUpdated {
        avatar_url: avatar_url(version),
    })))
}

/// `DELETE /api/workspace/avatar`
async fn delete_avatar(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    auth: Admin,
) -> Result<Response, ApiError> {
    let mut tx = state.db.begin().await.map_err(db("transaction"))?;
    let deleted = sqlx::query("DELETE FROM instance_avatar")
        .execute(&mut *tx)
        .await
        .map_err(db("suppression de l'avatar de l'espace"))?
        .rows_affected();
    if deleted > 0 {
        audit(
            &mut tx,
            Some(auth.user.id),
            "workspace.avatar.deleted",
            json!({ "ip": ip.to_string() }),
        )
        .await?;
    }
    tx.commit().await.map_err(db("transaction"))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_matching() {
        let tag = etag(42);
        let mut h = HeaderMap::new();
        assert!(!not_modified(&h, &tag));
        h.insert(
            header::IF_NONE_MATCH,
            "\"ws-41\", \"ws-42\"".parse().unwrap(),
        );
        assert!(not_modified(&h, &tag));
        h.insert(header::IF_NONE_MATCH, "W/\"ws-42\"".parse().unwrap());
        assert!(not_modified(&h, &tag));
        h.insert(header::IF_NONE_MATCH, "\"ws-4\"".parse().unwrap());
        assert!(!not_modified(&h, &tag));
    }

    #[test]
    fn only_owner_and_admin_can_edit() {
        assert!(can_edit("owner") && can_edit("admin"));
        for role in ["ops", "developer", "viewer", "inconnu", ""] {
            assert!(!can_edit(role), "{role}");
        }
    }
}
