//! Coffre de secrets de l'instance : chiffrement age (identite X25519) des
//! valeurs sensibles stockees en base. Le meme coffre sert au proxy pour ses
//! certificats (`shared::secretbox`).

pub use shared::secretbox::{SecretBox, SecretError};

/// Etiquettes de liaison (`SecretBox::seal_bound`) des secrets stockes en
/// base : un chiffre copie dans une autre ligne ou une autre colonne devient
/// illisible. Format `table|colonne|id de la ligne`.
pub mod labels {
    use uuid::Uuid;

    /// Mot de passe SMTP (ligne unique `id = true`).
    pub const SMTP_PASSWORD: &[u8] = b"smtp_settings|password_sealed|true";
    /// Cle privee de la GitHub App (ligne unique `id = true`).
    pub const GITHUB_PRIVATE_KEY: &[u8] = b"github_app|private_key_sealed|true";
    /// Secret de webhook de la GitHub App (ligne unique `id = true`).
    pub const GITHUB_WEBHOOK_SECRET: &[u8] = b"github_app|webhook_secret_sealed|true";

    /// Graine TOTP du compte, confirmee ou en attente d'enrolement.
    pub fn totp_seed(user_id: Uuid) -> Vec<u8> {
        format!("user_totp|secret_sealed|{user_id}").into_bytes()
    }

    /// Mot de passe d'un compte d'une base managee (`databases`, colonnes
    /// `app_password_sealed`, `admin_password_sealed`,
    /// `replication_password_sealed`) : `databases|<id>|app|admin|replication`.
    pub fn database_password(database_id: Uuid, account: shared::databases::Account) -> Vec<u8> {
        let account = match account {
            shared::databases::Account::App => "app",
            shared::databases::Account::Admin => "admin",
            shared::databases::Account::Replication => "replication",
        };
        format!("databases|{database_id}|{account}").into_bytes()
    }

    /// Nouveau mot de passe d'une rotation en attente (`database_ops`).
    pub fn database_op_password(op_id: Uuid) -> Vec<u8> {
        format!("database_ops|{op_id}|password").into_bytes()
    }

    /// Cle d'une destination de sauvegarde (`backup_destinations`, colonnes
    /// `access_key_sealed` et `secret_key_sealed`) :
    /// `backup_destinations|<id>|access_key|secret_key`.
    pub fn backup_destination_key(destination_id: Uuid, secret: bool) -> Vec<u8> {
        let column = if secret { "secret_key" } else { "access_key" };
        format!("backup_destinations|{destination_id}|{column}").into_bytes()
    }

    /// Identite age d'une cle de sauvegarde de serveur (`backup_keys`).
    pub fn backup_identity(key_id: Uuid) -> Vec<u8> {
        format!("backup_keys|{key_id}|identity").into_bytes()
    }

    /// Identifiant d'envoi multipart d'un element de sauvegarde
    /// (`backup_items.upload_id_sealed`).
    pub fn backup_upload_id(item_id: Uuid) -> Vec<u8> {
        format!("backup_items|{item_id}|upload_id").into_bytes()
    }
}
