//! Espace de travail (`/api/workspace`) : nom, avatar et couleurs du
//! dashboard, montres dans l'en-tete et le menu « Espaces ». Une instance
//! Ciphera porte une seule organisation : le menu liste cet espace seul.
//! Lecture : tout membre ; modification : administrateur ou proprietaire.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Nombre de couleurs d'avatar proposees (pastilles 0 a 3).
pub const AVATAR_COLORS: u8 = 4;

/// Taille maximale de l'image envoyee pour l'avatar de l'espace (512 Kio).
pub const WORKSPACE_AVATAR_MAX_BYTES: usize = 512 * 1024;

/// Dimensions maximales (largeur et hauteur) de l'image envoyee.
pub const WORKSPACE_AVATAR_MAX_DIMENSION: u32 = 1024;

/// Prereglage des couleurs du dashboard (liste fermee).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreset {
    Default,
    Ocean,
    Aurore,
    Braise,
    Foret,
    Mono,
    /// Deux couleurs choisies (`colors`).
    Custom,
}

impl ThemePreset {
    /// Valeur de la colonne `instance.theme_preset`.
    pub fn as_str(self) -> &'static str {
        match self {
            ThemePreset::Default => "default",
            ThemePreset::Ocean => "ocean",
            ThemePreset::Aurore => "aurore",
            ThemePreset::Braise => "braise",
            ThemePreset::Foret => "foret",
            ThemePreset::Mono => "mono",
            ThemePreset::Custom => "custom",
        }
    }

    pub fn parse(value: &str) -> Option<ThemePreset> {
        Some(match value {
            "default" => ThemePreset::Default,
            "ocean" => ThemePreset::Ocean,
            "aurore" => ThemePreset::Aurore,
            "braise" => ThemePreset::Braise,
            "foret" => ThemePreset::Foret,
            "mono" => ThemePreset::Mono,
            "custom" => ThemePreset::Custom,
            _ => return None,
        })
    }
}

/// Couleurs du dashboard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTheme {
    pub preset: ThemePreset,
    /// `custom` seulement (absent sinon) : exactement deux couleurs
    /// `#rrggbb` en minuscules (gauche, droite).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colors: Option<Vec<String>>,
}

impl WorkspaceTheme {
    /// `true` si `value` est une couleur `#rrggbb` en minuscules.
    pub fn valid_color(value: &str) -> bool {
        let bytes = value.as_bytes();
        bytes.len() == 7
            && bytes[0] == b'#'
            && bytes[1..]
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    }

    /// Couleurs presentes exactement pour `custom`, deux, au bon format.
    pub fn is_valid(&self) -> bool {
        match (&self.preset, &self.colors) {
            (ThemePreset::Custom, Some(colors)) => {
                colors.len() == 2 && colors.iter().all(|c| Self::valid_color(c))
            }
            (ThemePreset::Custom, None) => false,
            (_, colors) => colors.is_none(),
        }
    }
}

/// Reponse de `GET|PATCH /api/workspace`.
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct Workspace {
    /// Identifiant de l'instance : renvoye seulement aux comptes qui peuvent
    /// modifier l'espace (`can_edit`), absent sinon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    /// Identifiant court de l'organisation (Parametres › General) : comme
    /// `id`, seulement pour `can_edit` (et absent s'il n'est pas defini).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// Comptes de l'organisation (visible de tous les membres).
    pub members: i64,
    /// Pastille de l'avatar sans image (0 a 3).
    pub avatar_color: u8,
    /// URL (meme origine, versionnee) de l'image de l'avatar.
    pub avatar_url: Option<String>,
    pub theme: WorkspaceTheme,
    /// Le compte connecte peut modifier l'espace (administrateur ou
    /// proprietaire).
    pub can_edit: bool,
}

/// Corps de `PATCH /api/workspace` (champs absents : inchanges).
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateWorkspace {
    /// 1 a 100 caracteres, sans caractere de controle.
    pub name: Option<String>,
    /// 0 a 3.
    #[schema(minimum = 0, maximum = 3)]
    pub avatar_color: Option<u8>,
    pub theme: Option<WorkspaceTheme>,
}

/// Reponse de `PUT /api/workspace/avatar`.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceAvatarUpdated {
    /// URL (meme origine, versionnee) de l'avatar re-encode.
    pub avatar_url: String,
}

/// Espace courant (seul espace de l'instance).
#[utoipa::path(
    get,
    path = "/api/workspace",
    tag = "workspace",
    responses(
        (status = 200, description = "Espace courant", body = Workspace),
        (status = 404, description = "Instance non configuree"),
    )
)]
#[allow(dead_code)]
pub fn get_workspace() {}

/// Modifie le nom, la couleur d'avatar ou les couleurs du dashboard.
#[utoipa::path(
    patch,
    path = "/api/workspace",
    tag = "workspace",
    request_body = UpdateWorkspace,
    params(("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)")),
    responses(
        (status = 200, description = "Espace enregistre", body = Workspace),
        (status = 403, description = "Administrateur requis, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Instance non configuree"),
        (status = 422, description = "`validation_failed` (nom, couleur, theme, champ inconnu)"),
    )
)]
#[allow(dead_code)]
pub fn patch_workspace() {}

/// Avatar de l'espace : PNG 256x256 re-encode par le serveur.
#[utoipa::path(
    get,
    path = "/api/workspace/avatar",
    tag = "workspace",
    responses(
        (status = 200, description = "Image PNG", content_type = "image/png", body = Vec<u8>),
        (status = 304, description = "Inchange (`If-None-Match`)"),
        (status = 404, description = "Aucun avatar"),
    )
)]
#[allow(dead_code)]
pub fn get_workspace_avatar() {}

/// Remplace l'avatar de l'espace : PNG, JPEG ou WebP de 512 Kio et
/// 1024 x 1024 au plus (format lu dans les octets) ; recadre, reduit et
/// re-encode en PNG (metadonnees retirees).
#[utoipa::path(
    put,
    path = "/api/workspace/avatar",
    tag = "workspace",
    request_body(content = Vec<u8>, content_type = "application/octet-stream", description = "Image PNG, JPEG ou WebP"),
    params(("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)")),
    responses(
        (status = 200, description = "Avatar enregistre", body = WorkspaceAvatarUpdated),
        (status = 403, description = "Administrateur requis, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Instance non configuree"),
        (status = 413, description = "Plus de 512 Kio"),
        (status = 415, description = "Format autre que PNG, JPEG ou WebP"),
        (status = 422, description = "Image illisible, plus grande que 1024 x 1024, plus petite que 16 x 16 ou plus allongee que 4:1"),
        (status = 429, description = "Trop d'envois ; en-tete Retry-After"),
    )
)]
#[allow(dead_code)]
pub fn put_workspace_avatar() {}

/// Supprime l'avatar de l'espace (retour a la pastille de couleur).
#[utoipa::path(
    delete,
    path = "/api/workspace/avatar",
    tag = "workspace",
    params(("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)")),
    responses(
        (status = 204, description = "Avatar supprime (ou absent)"),
        (status = 403, description = "Administrateur requis, ou jeton CSRF absent ou invalide"),
    )
)]
#[allow(dead_code)]
pub fn delete_workspace_avatar() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(json: &str) -> Result<WorkspaceTheme, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[test]
    fn colors_are_strict_lowercase_hex() {
        for ok in ["#000000", "#7c4dff", "#ffffff", "#0a1b2c"] {
            assert!(WorkspaceTheme::valid_color(ok), "{ok}");
        }
        for bad in [
            "#FFFFFF",
            "#fff",
            "7c4dff",
            "#7c4dff00",
            "#7c4dfg",
            " #7c4dff",
            "#7c4dff ",
            "red",
            "#7c4d\u{ff}",
            "",
            "url(x)",
            "#12345;",
        ] {
            assert!(!WorkspaceTheme::valid_color(bad), "{bad:?}");
        }
    }

    #[test]
    fn presets_are_a_closed_list() {
        for p in [
            "default", "ocean", "aurore", "braise", "foret", "mono", "custom",
        ] {
            let t = theme(&format!(r#"{{"preset":"{p}"}}"#)).unwrap();
            assert_eq!(t.preset.as_str(), p);
            assert_eq!(ThemePreset::parse(p), Some(t.preset));
        }
        for bad in ["Default", "neon", "", "default;"] {
            assert!(theme(&format!(r#"{{"preset":"{bad}"}}"#)).is_err(), "{bad}");
            assert_eq!(ThemePreset::parse(bad), None);
        }
    }

    #[test]
    fn custom_needs_exactly_two_colors_and_others_none() {
        let ok = theme(r##"{"preset":"custom","colors":["#7c4dff","#f97316"]}"##).unwrap();
        assert!(ok.is_valid());
        for bad in [
            r#"{"preset":"custom"}"#,
            r##"{"preset":"custom","colors":["#7c4dff"]}"##,
            r##"{"preset":"custom","colors":["#7c4dff","#f97316","#000000"]}"##,
            r##"{"preset":"custom","colors":["#7C4DFF","#f97316"]}"##,
            r##"{"preset":"custom","colors":["#7c4dff","red"]}"##,
            r##"{"preset":"ocean","colors":["#7c4dff","#f97316"]}"##,
        ] {
            assert!(!theme(bad).unwrap().is_valid(), "{bad}");
        }
        assert!(theme(r#"{"preset":"ocean"}"#).unwrap().is_valid());
    }

    #[test]
    fn unknown_fields_are_refused() {
        assert!(theme(r#"{"preset":"ocean","css":"x"}"#).is_err());
        assert!(serde_json::from_str::<UpdateWorkspace>(r#"{"slug":"x"}"#).is_err());
        assert!(serde_json::from_str::<UpdateWorkspace>(r#"{"avatar_url":"https://x"}"#).is_err());
        assert!(serde_json::from_str::<UpdateWorkspace>(r#"{"avatar_color":300}"#).is_err());
        let ok: UpdateWorkspace =
            serde_json::from_str(r#"{"name":"Acme","avatar_color":2,"theme":{"preset":"mono"}}"#)
                .unwrap();
        assert_eq!(ok.avatar_color, Some(2));
    }
}
