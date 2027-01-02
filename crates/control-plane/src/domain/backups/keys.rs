//! Cles de chiffrement des sauvegardes (D4) : une identite age X25519 par
//! serveur, scellee (`backup_keys|<id>|identity`), dont seul le destinataire
//! public part vers un noeud pour une sauvegarde ; et la cle de secours de
//! l'instance, dont seul le destinataire public est garde.
//!
//! Les identites sont tirees par `age` (generateur du systeme). Aucune ne
//! sort d'ici autrement que dans un `Zeroizing<String>`.

use std::str::FromStr;

use age::secrecy::ExposeSecret;
use age::x25519::Identity;
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::BackupError;
use crate::secrets::{SecretBox, labels};

/// Cle courante d'un serveur : identifiant et destinataire public `age1…`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerKey {
    pub id: Uuid,
    pub recipient: String,
}

/// Cle courante du serveur, sans creation.
async fn current(conn: &mut PgConnection, server: Uuid) -> sqlx::Result<Option<ServerKey>> {
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, recipient FROM backup_keys WHERE server_id = $1 AND retired_at IS NULL",
    )
    .bind(server)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(id, recipient)| ServerKey { id, recipient }))
}

/// Nouvelle identite, scellee avec l'etiquette de sa ligne, inseree comme cle
/// courante du serveur si aucune ne l'est (`None` : une autre l'est deja).
async fn insert_new(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    server: Uuid,
) -> Result<Option<ServerKey>, BackupError> {
    let id = Uuid::new_v4();
    let identity = Identity::generate();
    let recipient = identity.to_public().to_string();
    let sealed = secrets
        .seal_bound(
            &labels::backup_identity(id),
            identity.to_string().expose_secret().as_bytes(),
        )
        .map_err(|_| BackupError::Seal)?;
    let inserted = sqlx::query(
        "INSERT INTO backup_keys (id, server_id, recipient, identity_sealed) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (server_id) WHERE retired_at IS NULL DO NOTHING",
    )
    .bind(id)
    .bind(server)
    .bind(&recipient)
    .bind(sealed)
    .execute(conn)
    .await?;
    Ok((inserted.rows_affected() == 1).then_some(ServerKey { id, recipient }))
}

/// Cle courante du serveur, creee au besoin. Deux creations concurrentes
/// gardent la premiere inseree.
pub async fn current_key(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    server: Uuid,
) -> Result<ServerKey, BackupError> {
    if let Some(key) = current(conn, server).await? {
        return Ok(key);
    }
    if let Some(key) = insert_new(conn, secrets, server).await? {
        return Ok(key);
    }
    current(conn, server).await?.ok_or(BackupError::NotFound)
}

/// Retire la cle courante du serveur (elle reste lisible par
/// [`open_identity`]) et en cree une nouvelle, sous `store::lock_server`
/// (pris ici, jusqu'a la fin de la transaction de l'appelant).
pub async fn rotate_key(
    tx: &mut Transaction<'_, Postgres>,
    secrets: &SecretBox,
    server: Uuid,
) -> Result<ServerKey, BackupError> {
    super::store::lock_server(tx, server).await?;
    let conn: &mut PgConnection = tx;
    sqlx::query(
        "UPDATE backup_keys SET retired_at = now() WHERE server_id = $1 AND retired_at IS NULL",
    )
    .bind(server)
    .execute(&mut *conn)
    .await?;
    current_key(conn, secrets, server).await
}

/// Identite age (`AGE-SECRET-KEY-1…`) de la cle `key`, courante ou retiree,
/// ouverte avec l'etiquette de sa ligne : un chiffre recopie d'une autre
/// ligne est illisible (`Seal`).
pub async fn open_identity(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    key: Uuid,
) -> Result<Zeroizing<String>, BackupError> {
    let sealed: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT identity_sealed FROM backup_keys WHERE id = $1")
            .bind(key)
            .fetch_optional(conn)
            .await?;
    let sealed = sealed.ok_or(BackupError::NotFound)?;
    let clear = secrets
        .open_bound(&labels::backup_identity(key), &sealed)
        .map_err(|_| BackupError::Seal)?;
    let text = std::str::from_utf8(&clear).map_err(|_| BackupError::Seal)?;
    // Une identite illisible par age ne part jamais vers un noeud.
    Identity::from_str(text).map_err(|_| BackupError::Seal)?;
    Ok(Zeroizing::new(text.to_owned()))
}

/// Cle de secours courante : identifiant et destinataire public.
pub async fn recovery_recipient(conn: &mut PgConnection) -> sqlx::Result<Option<(Uuid, String)>> {
    sqlx::query_as("SELECT id, recipient FROM backup_recovery_keys WHERE retired_at IS NULL")
        .fetch_optional(conn)
        .await
}

/// Nouvelle cle de secours : l'ancienne est retiree, seul le destinataire
/// public est garde, et le secret (`AGE-SECRET-KEY-1…`) est rendu une seule
/// fois, a montrer au proprietaire. L'ancien secret reste necessaire pour
/// lire les sauvegardes deja faites : l'interface doit le dire. Verrou
/// consultatif jusqu'a la fin de la transaction de l'appelant.
pub async fn create_recovery(
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
) -> Result<Zeroizing<String>, BackupError> {
    let conn: &mut PgConnection = tx;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('ciphera.backup_recovery'))")
        .execute(&mut *conn)
        .await?;
    let identity = Identity::generate();
    let secret = Zeroizing::new(identity.to_string().expose_secret().to_owned());
    sqlx::query("UPDATE backup_recovery_keys SET retired_at = now() WHERE retired_at IS NULL")
        .execute(&mut *conn)
        .await?;
    sqlx::query("INSERT INTO backup_recovery_keys (id, recipient, created_by) VALUES ($1, $2, $3)")
        .bind(Uuid::new_v4())
        .bind(identity.to_public().to_string())
        .bind(actor)
        .execute(conn)
        .await?;
    Ok(secret)
}
