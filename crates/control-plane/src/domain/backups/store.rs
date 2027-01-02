//! Acces a la base du plan de controle pour les sauvegardes : destination
//! de chaque serveur (identifiants scelles, versionnee, D3), planification
//! (D7) et interrupteurs par cible.
//!
//! Les fonctions qui verrouillent ([`lock_server`], [`set_destination`],
//! [`remove_destination`]) prennent une transaction ouverte par l'appelant :
//! le verrou tient jusqu'a sa fin, et il ne peut pas etre pris hors
//! transaction par erreur (il y serait rendu aussitot).

use jiff::Timestamp;
use shared::backups::{
    Endpoint, EndpointError, Frequency, Provider, RETENTION_DAYS, parse_endpoint,
    supabase_endpoint, valid_bucket, valid_prefix, valid_region,
};
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    BackupError, Credentials, DestinationView, Field, NewDestination, Schedule, Target, keys,
};
use crate::domain::environments::SERVER_OR_LOCAL;
use crate::secrets::{SecretBox, labels};

/// Longueur maximale d'une cle d'acces S3 (AWS : 128).
pub const MAX_ACCESS_KEY_LEN: usize = 128;
/// Longueur maximale d'une cle secrete S3.
pub const MAX_SECRET_KEY_LEN: usize = 256;
/// Cle d'acces assez longue pour montrer ses 4 derniers caracteres : en
/// dessous, l'indice en devoilerait une trop grande part.
const HINT_MIN_KEY_LEN: usize = 12;
/// Caracteres de la cle d'acces montres par l'indice.
const HINT_LEN: usize = 4;
/// Quota maximal d'une destination, en Go (CHECK SQL).
const MAX_QUOTA_GB: i32 = 1_000_000;

fn decode<E>(e: E) -> sqlx::Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    sqlx::Error::Decode(Box::new(e))
}

fn bad_value(what: &'static str) -> sqlx::Error {
    sqlx::Error::Decode(what.into())
}

fn timestamp(us: Option<i64>) -> sqlx::Result<Option<Timestamp>> {
    us.map(Timestamp::from_microsecond)
        .transpose()
        .map_err(decode)
}

/// Verrou consultatif des sauvegardes du serveur, jusqu'a la fin de la
/// transaction de l'appelant : destination, cles et travaux du serveur.
pub async fn lock_server(tx: &mut Transaction<'_, Postgres>, server: Uuid) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('ciphera-backups:' || $1::text, 0))")
        .bind(server)
        .execute(&mut **tx)
        .await
        .map(|_| ())
}

#[derive(sqlx::FromRow)]
struct DestinationRow {
    id: Uuid,
    server_id: Uuid,
    provider: String,
    endpoint: String,
    region: String,
    bucket: String,
    prefix: String,
    path_style: bool,
    access_key_hint: String,
    quota_gb: Option<i32>,
    verified_us: Option<i64>,
}

impl DestinationRow {
    fn into_view(self) -> sqlx::Result<DestinationView> {
        Ok(DestinationView {
            id: self.id,
            server_id: self.server_id,
            provider: Provider::parse(&self.provider)
                .ok_or_else(|| bad_value("fournisseur inconnu"))?,
            endpoint: self.endpoint,
            region: self.region,
            bucket: self.bucket,
            prefix: self.prefix,
            path_style: self.path_style,
            access_key_hint: self.access_key_hint,
            quota_gb: self.quota_gb,
            verified_at: timestamp(self.verified_us)?,
        })
    }
}

/// Destination courante du serveur (jamais une destination retiree).
pub async fn destination(
    conn: &mut PgConnection,
    server: Uuid,
) -> sqlx::Result<Option<DestinationView>> {
    let row: Option<DestinationRow> = sqlx::query_as(
        "SELECT id, server_id, provider, endpoint, region, bucket, prefix, path_style, \
                access_key_hint, quota_gb, \
                (extract(epoch FROM verified_at) * 1000000)::int8 AS verified_us \
         FROM backup_destinations WHERE server_id = $1 AND retired_at IS NULL",
    )
    .bind(server)
    .fetch_optional(conn)
    .await?;
    row.map(DestinationRow::into_view).transpose()
}

/// Cle S3 saisie : 1 a `max` octets ASCII imprimables, sans espace.
fn valid_key(key: &str, max: usize) -> bool {
    (1..=max).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic())
}

/// Indice de la cle d'acces : ses 4 derniers caracteres, ou rien pour une
/// cle courte.
fn hint(access_key: &str) -> String {
    if access_key.len() >= HINT_MIN_KEY_LEN {
        access_key[access_key.len() - HINT_LEN..].to_owned()
    } else {
        String::new()
    }
}

/// Endpoint normalise ([`Endpoint::to_url`]) ; pour Supabase, la seule forme
/// admise est celle de [`supabase_endpoint`].
fn checked_endpoint(
    provider: Provider,
    raw: &str,
    allow_private: bool,
) -> Result<String, BackupError> {
    let endpoint: Endpoint =
        parse_endpoint(raw, allow_private).map_err(BackupError::InvalidDestination)?;
    let url = endpoint.to_url();
    if provider == Provider::Supabase {
        let preset = endpoint
            .host
            .strip_suffix(".supabase.co")
            .and_then(supabase_endpoint);
        if preset.as_deref() != Some(url.as_str()) {
            return Err(BackupError::InvalidDestination(EndpointError::Invalid));
        }
    }
    Ok(url)
}

/// Champs non secrets valides de la saisie.
fn check_fields(new: &NewDestination) -> Result<(), BackupError> {
    if !valid_bucket(&new.bucket) {
        return Err(BackupError::Invalid(Field::Bucket));
    }
    if !valid_region(&new.region) {
        return Err(BackupError::Invalid(Field::Region));
    }
    if !valid_prefix(&new.prefix) {
        return Err(BackupError::Invalid(Field::Prefix));
    }
    if new
        .quota_gb
        .is_some_and(|q| !(1..=MAX_QUOTA_GB).contains(&q))
    {
        return Err(BackupError::Invalid(Field::Quota));
    }
    Ok(())
}

/// Les deux cles, validees, ou aucune ; une seule : `CredentialsRequired`.
fn keys_of(new: &NewDestination) -> Result<Option<(&str, &str)>, BackupError> {
    match (&new.access_key, &new.secret_key) {
        (None, None) => Ok(None),
        (Some(a), Some(s)) => {
            if !valid_key(a, MAX_ACCESS_KEY_LEN) {
                return Err(BackupError::Invalid(Field::AccessKey));
            }
            if !valid_key(s, MAX_SECRET_KEY_LEN) {
                return Err(BackupError::Invalid(Field::SecretKey));
            }
            Ok(Some((a.as_str(), s.as_str())))
        }
        _ => Err(BackupError::CredentialsRequired),
    }
}

fn seal(secrets: &SecretBox, label: &[u8], value: &str) -> Result<Vec<u8>, BackupError> {
    secrets
        .seal_bound(label, value.as_bytes())
        .map_err(|_| BackupError::Seal)
}

fn open(
    secrets: &SecretBox,
    label: &[u8],
    sealed: &[u8],
) -> Result<Zeroizing<String>, BackupError> {
    let clear = secrets
        .open_bound(label, sealed)
        .map_err(|_| BackupError::Seal)?;
    let text = std::str::from_utf8(&clear).map_err(|_| BackupError::Seal)?;
    Ok(Zeroizing::new(text.to_owned()))
}

async fn server_exists(conn: &mut PgConnection, server: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM servers WHERE id = $1)")
        .bind(server)
        .fetch_one(conn)
        .await
}

/// Enregistre la destination du serveur (D3), sous [`lock_server`].
///
/// - Premiere destination, ou endpoint, bucket ou fournisseur change : les
///   deux cles sont exigees (`CredentialsRequired`), une nouvelle ligne est
///   creee, l'ancienne est retiree (ses elements la gardent) et la cle age du
///   serveur est tournee.
/// - Sinon : region, style de chemin, prefixe et quota changent en place ;
///   les cles ne sont remplacees que si les deux sont fournies.
///
/// Supabase est toujours en style de chemin (preregle, D2). Toute
/// modification remet `verified_at` a vide. Rend l'identifiant de la
/// destination courante.
pub async fn set_destination(
    tx: &mut Transaction<'_, Postgres>,
    secrets: &SecretBox,
    server: Uuid,
    new: NewDestination,
    allow_private: bool,
    actor: Uuid,
) -> Result<Uuid, BackupError> {
    lock_server(tx, server).await?;
    let conn: &mut PgConnection = tx;
    if !server_exists(conn, server).await? {
        return Err(BackupError::NotFound);
    }
    let path_style = new.path_style || new.provider == Provider::Supabase;
    let endpoint = checked_endpoint(new.provider, &new.endpoint, allow_private)?;
    check_fields(&new)?;
    let keys_given = keys_of(&new)?;

    let current: Option<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT id, provider, endpoint, bucket FROM backup_destinations \
         WHERE server_id = $1 AND retired_at IS NULL FOR UPDATE",
    )
    .bind(server)
    .fetch_optional(&mut *conn)
    .await?;
    let same = current.as_ref().and_then(|(id, provider, url, bucket)| {
        (provider == new.provider.as_str() && *url == endpoint && *bucket == new.bucket)
            .then_some(*id)
    });

    if let Some(id) = same {
        sqlx::query(
            "UPDATE backup_destinations SET region = $2, prefix = $3, path_style = $4, \
                    quota_gb = $5, verified_at = NULL, updated_by = $6, updated_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(&new.region)
        .bind(&new.prefix)
        .bind(path_style)
        .bind(new.quota_gb)
        .bind(actor)
        .execute(&mut *conn)
        .await?;
        if let Some((access, secret)) = keys_given {
            sqlx::query(
                "UPDATE backup_destinations SET access_key_sealed = $2, secret_key_sealed = $3, \
                        access_key_hint = $4 WHERE id = $1",
            )
            .bind(id)
            .bind(seal(
                secrets,
                &labels::backup_destination_key(id, false),
                access,
            )?)
            .bind(seal(
                secrets,
                &labels::backup_destination_key(id, true),
                secret,
            )?)
            .bind(hint(access))
            .execute(&mut *conn)
            .await?;
        }
        return Ok(id);
    }

    let (access, secret) = keys_given.ok_or(BackupError::CredentialsRequired)?;
    if let Some((old, ..)) = current {
        sqlx::query(
            "UPDATE backup_destinations SET retired_at = now(), updated_by = $2, \
                    updated_at = now() WHERE id = $1",
        )
        .bind(old)
        .bind(actor)
        .execute(&mut *conn)
        .await?;
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO backup_destinations (id, server_id, provider, endpoint, region, bucket, \
                                          prefix, path_style, access_key_sealed, \
                                          secret_key_sealed, access_key_hint, quota_gb, \
                                          updated_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(id)
    .bind(server)
    .bind(new.provider.as_str())
    .bind(&endpoint)
    .bind(&new.region)
    .bind(&new.bucket)
    .bind(&new.prefix)
    .bind(path_style)
    .bind(seal(
        secrets,
        &labels::backup_destination_key(id, false),
        access,
    )?)
    .bind(seal(
        secrets,
        &labels::backup_destination_key(id, true),
        secret,
    )?)
    .bind(hint(access))
    .bind(new.quota_gb)
    .bind(actor)
    .execute(&mut *conn)
    .await?;
    // Nouvelle destination : nouvelle cle (D4) ; les anciennes restent
    // lisibles pour les elements deja envoyes.
    keys::rotate_key(tx, secrets, server).await?;
    Ok(id)
}

/// Identifiants de la destination `destination`, courante ou retiree, chacun
/// ouvert avec l'etiquette de sa colonne. Cles deja effacees par
/// [`purge_retired`] : `NoDestination`.
pub async fn open_credentials(
    conn: &mut PgConnection,
    secrets: &SecretBox,
    destination: Uuid,
) -> Result<Credentials, BackupError> {
    let sealed: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT access_key_sealed, secret_key_sealed FROM backup_destinations WHERE id = $1",
    )
    .bind(destination)
    .fetch_optional(conn)
    .await?;
    let (access, secret) = sealed.ok_or(BackupError::NotFound)?;
    if access.is_empty() || secret.is_empty() {
        return Err(BackupError::NoDestination);
    }
    Ok(Credentials {
        access_key: open(
            secrets,
            &labels::backup_destination_key(destination, false),
            &access,
        )?,
        secret_key: open(
            secrets,
            &labels::backup_destination_key(destination, true),
            &secret,
        )?,
    })
}

/// Un travail tourne sur le serveur : element en cours, ou restauration en
/// verification ou en application.
async fn job_running(conn: &mut PgConnection, server: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM backup_items WHERE server_id = $1 AND state = 'running') \
             OR EXISTS (SELECT 1 FROM restores WHERE server_id = $1 \
                        AND state IN ('verifying', 'restoring'))",
    )
    .bind(server)
    .fetch_one(conn)
    .await
}

/// Retire la destination courante du serveur (`retired_at`), sans la
/// supprimer : ses elements restent restaurables. Refuse pendant un travail
/// (`Running`) ; aucune destination : `NoDestination`.
pub async fn remove_destination(
    tx: &mut Transaction<'_, Postgres>,
    server: Uuid,
    actor: Uuid,
) -> Result<(), BackupError> {
    lock_server(tx, server).await?;
    let conn: &mut PgConnection = tx;
    if job_running(conn, server).await? {
        return Err(BackupError::Running);
    }
    let done = sqlx::query(
        "UPDATE backup_destinations SET retired_at = now(), updated_by = $2, updated_at = now() \
         WHERE server_id = $1 AND retired_at IS NULL",
    )
    .bind(server)
    .bind(actor)
    .execute(conn)
    .await?;
    if done.rows_affected() == 0 {
        return Err(BackupError::NoDestination);
    }
    Ok(())
}

/// Efface les cles des destinations retirees qui n'ont plus d'element vivant
/// (non supprime) : la ligne est supprimee si aucun element ne la reference,
/// sinon ses chiffres sont vides. Rend le nombre de destinations traitees.
pub async fn purge_retired(conn: &mut PgConnection) -> sqlx::Result<u32> {
    let deleted = sqlx::query(
        "DELETE FROM backup_destinations d WHERE d.retired_at IS NOT NULL \
           AND NOT EXISTS (SELECT 1 FROM backup_items i WHERE i.destination_id = d.id)",
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    let blanked = sqlx::query(
        "UPDATE backup_destinations d SET access_key_sealed = '\\x', secret_key_sealed = '\\x' \
         WHERE d.retired_at IS NOT NULL AND octet_length(d.access_key_sealed) > 0 \
           AND NOT EXISTS (SELECT 1 FROM backup_items i \
                           WHERE i.destination_id = d.id AND i.deleted_at IS NULL)",
    )
    .execute(conn)
    .await?
    .rows_affected();
    u32::try_from(deleted + blanked).map_err(decode)
}

#[derive(sqlx::FromRow)]
struct ScheduleRow {
    enabled: bool,
    frequency: String,
    hour: i16,
    timezone: String,
    retention_days: i16,
    next_run_us: Option<i64>,
}

/// Planification du serveur ; sans ligne, les valeurs par defaut
/// ([`Schedule::default`]).
pub async fn schedule(conn: &mut PgConnection, server: Uuid) -> sqlx::Result<Schedule> {
    let row: Option<ScheduleRow> = sqlx::query_as(
        "SELECT enabled, frequency, hour, timezone, retention_days, \
                (extract(epoch FROM next_run_at) * 1000000)::int8 AS next_run_us \
         FROM backup_schedules WHERE server_id = $1",
    )
    .bind(server)
    .fetch_optional(conn)
    .await?;
    let Some(r) = row else {
        return Ok(Schedule::default());
    };
    Ok(Schedule {
        enabled: r.enabled,
        frequency: Frequency::parse(&r.frequency).ok_or_else(|| bad_value("frequence inconnue"))?,
        hour: u8::try_from(r.hour).map_err(decode)?,
        timezone: r.timezone,
        retention_days: u16::try_from(r.retention_days).map_err(decode)?,
        next_run_at: timestamp(r.next_run_us)?,
    })
}

/// Enregistre la planification du serveur : heure de 0 a 23, retention des
/// choix de la spec, fuseau IANA exact. `next_run_at` est remis a vide : la
/// planification recalcule l'echeance.
pub async fn set_schedule(
    conn: &mut PgConnection,
    server: Uuid,
    s: &Schedule,
    actor: Uuid,
) -> Result<(), BackupError> {
    if s.hour > 23 {
        return Err(BackupError::Invalid(Field::Hour));
    }
    if !RETENTION_DAYS.contains(&s.retention_days) {
        return Err(BackupError::Invalid(Field::Retention));
    }
    if !crate::http::me::valid_timezone(&s.timezone) {
        return Err(BackupError::Invalid(Field::Timezone));
    }
    if !server_exists(conn, server).await? {
        return Err(BackupError::NotFound);
    }
    sqlx::query(
        "INSERT INTO backup_schedules (server_id, enabled, frequency, hour, timezone, \
                                       retention_days, next_run_at, updated_by, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, NULL, $7, now()) \
         ON CONFLICT (server_id) DO UPDATE SET enabled = EXCLUDED.enabled, \
             frequency = EXCLUDED.frequency, hour = EXCLUDED.hour, \
             timezone = EXCLUDED.timezone, retention_days = EXCLUDED.retention_days, \
             next_run_at = NULL, updated_by = EXCLUDED.updated_by, updated_at = now()",
    )
    .bind(server)
    .bind(s.enabled)
    .bind(s.frequency.as_str())
    .bind(i16::from(s.hour))
    .bind(&s.timezone)
    .bind(i16::try_from(s.retention_days).map_err(|_| BackupError::Invalid(Field::Retention))?)
    .bind(actor)
    .execute(conn)
    .await?;
    Ok(())
}

/// Interrupteur d'une cible. `quiesce` (arret pendant la copie) ne vaut que
/// pour un environnement ; il est ignore pour une base.
pub async fn set_target(
    conn: &mut PgConnection,
    target: Target,
    enabled: bool,
    quiesce: bool,
) -> Result<(), BackupError> {
    let done = match target {
        Target::Database(id) => {
            sqlx::query("UPDATE databases SET backups_enabled = $2 WHERE id = $1")
                .bind(id)
                .bind(enabled)
                .execute(conn)
                .await?
        }
        Target::Environment(id) => {
            sqlx::query(
                "INSERT INTO environment_backups (environment_id, enabled, quiesce) \
                 SELECT id, $2, $3 FROM environments WHERE id = $1 \
                 ON CONFLICT (environment_id) DO UPDATE \
                     SET enabled = EXCLUDED.enabled, quiesce = EXCLUDED.quiesce",
            )
            .bind(id)
            .bind(enabled)
            .bind(quiesce)
            .execute(conn)
            .await?
        }
    };
    if done.rows_affected() == 0 {
        return Err(BackupError::NotFound);
    }
    Ok(())
}

/// Cibles du serveur : bases en marche (`running`) puis environnements
/// places sur lui, activees seulement, ou toutes (`all`, snapshot de
/// serveur, D6). Un environnement encore sans serveur compte pour le
/// serveur local ([`SERVER_OR_LOCAL`], regle de la migration 0051).
pub async fn targets(
    conn: &mut PgConnection,
    server: Uuid,
    all: bool,
) -> sqlx::Result<Vec<Target>> {
    let databases: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM databases WHERE server_id = $1 AND state = 'running' \
           AND ($2 OR backups_enabled) ORDER BY name",
    )
    .bind(server)
    .bind(all)
    .fetch_all(&mut *conn)
    .await?;
    // Requete fixe : `SERVER_OR_LOCAL` est une constante.
    let environments: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT e.id FROM environments e \
         LEFT JOIN environment_backups b ON b.environment_id = e.id \
         WHERE {SERVER_OR_LOCAL} = $1 AND ($2 OR COALESCE(b.enabled, false)) \
         ORDER BY e.project_id, e.name"
    )))
    .bind(server)
    .bind(all)
    .fetch_all(conn)
    .await?;
    Ok(databases
        .into_iter()
        .map(Target::Database)
        .chain(environments.into_iter().map(Target::Environment))
        .collect())
}
