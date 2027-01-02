//! Domaine `backups` (v0.2, tranche 4, tache 2) : destinations S3 scellees
//! et en ecriture seule, versionnees (D3), cles age par serveur, cle de
//! secours jamais stockee, planification par defaut, cibles d'un serveur.
//! PostgreSQL requis (voir `common::database`).

mod common;

use std::str::FromStr;

use control_plane::domain::backups::{
    BackupError, Credentials, Field, NewDestination, Schedule, Target, keys, store,
};
use control_plane::secrets::SecretBox;
use shared::backups::{EndpointError, Frequency, Provider};
use sqlx::PgPool;
use uuid::Uuid;
use zeroize::Zeroizing;

const IMAGE: &str = "docker.io/library/redis:8@sha256:0000000000000000000000000000000000000000000000000000000000000000";

fn secret_box() -> SecretBox {
    SecretBox::from_identity(age::x25519::Identity::generate())
}

/// Cle de test aleatoire : `len` caracteres hexadecimaux majuscules.
fn random_key(len: usize) -> Zeroizing<String> {
    let mut raw = vec![0u8; len.div_ceil(2)];
    aws_lc_rs::rand::fill(&mut raw).unwrap();
    let hex: String = raw.iter().map(|b| format!("{b:02X}")).collect();
    Zeroizing::new(hex[..len].to_owned())
}

async fn add_user(db: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, email, password_hash, role) VALUES ($1, $2, 'x', 'owner')")
        .bind(id)
        .bind(format!("{id}@example.test"))
        .execute(db)
        .await
        .unwrap();
    id
}

async fn add_server(db: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint, proto_version, last_seen_at) \
         VALUES ($1, $2, 'remote', 'node', $1::text, 9, now())",
    )
    .bind(id)
    .bind(format!("node-{}", id.simple()))
    .execute(db)
    .await
    .unwrap();
    id
}

async fn add_database(db: &PgPool, server: Uuid, name: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO databases (id, name, engine, version, image, server_id, storage_gb, \
                                app_password_sealed, admin_password_sealed, state) \
         VALUES ($1, $2, 'redis', '8', $3, $4, 10, '\\x00', '\\x00', 'running')",
    )
    .bind(id)
    .bind(name)
    .bind(IMAGE)
    .bind(server)
    .execute(db)
    .await
    .unwrap();
    id
}

async fn add_environment(db: &PgPool, project: Uuid, name: &str, server: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO environments (id, project_id, name, server_id) VALUES ($1, $2, $3, $4)",
    )
    .bind(id)
    .bind(project)
    .bind(name)
    .bind(server)
    .execute(db)
    .await
    .unwrap();
    id
}

async fn add_project(db: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects (id, name, source_kind, build_kind) \
         VALUES ($1, $2, 'git', 'railpack')",
    )
    .bind(id)
    .bind(format!("p-{}", &id.simple().to_string()[..8]))
    .execute(db)
    .await
    .unwrap();
    id
}

struct Ctx {
    db: PgPool,
    _pg: common::TestDb,
    secrets: SecretBox,
    server: Uuid,
    actor: Uuid,
}

impl Ctx {
    async fn new() -> Self {
        let (db, pg) = common::database().await;
        let server = add_server(&db).await;
        let actor = add_user(&db).await;
        Ctx {
            db,
            _pg: pg,
            secrets: secret_box(),
            server,
            actor,
        }
    }

    async fn conn(&self) -> sqlx::pool::PoolConnection<sqlx::Postgres> {
        self.db.acquire().await.unwrap()
    }

    async fn set(&self, new: NewDestination) -> Result<Uuid, BackupError> {
        self.set_on(self.server, new, false).await
    }

    async fn set_on(
        &self,
        server: Uuid,
        new: NewDestination,
        allow_private: bool,
    ) -> Result<Uuid, BackupError> {
        let mut tx = self.db.begin().await.unwrap();
        let id = store::set_destination(
            &mut tx,
            &self.secrets,
            server,
            new,
            allow_private,
            self.actor,
        )
        .await?;
        tx.commit().await.unwrap();
        Ok(id)
    }

    /// `remove_destination` dans sa propre transaction.
    async fn remove(&self, server: Uuid) -> Result<(), BackupError> {
        let mut tx = self.db.begin().await.unwrap();
        store::remove_destination(&mut tx, server, self.actor).await?;
        tx.commit().await.unwrap();
        Ok(())
    }

    /// `rotate_key` dans sa propre transaction.
    async fn rotate(&self) -> keys::ServerKey {
        let mut tx = self.db.begin().await.unwrap();
        let key = keys::rotate_key(&mut tx, &self.secrets, self.server)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        key
    }

    /// `create_recovery` dans sa propre transaction.
    async fn recovery(&self) -> Zeroizing<String> {
        let mut tx = self.db.begin().await.unwrap();
        let secret = keys::create_recovery(&mut tx, self.actor).await.unwrap();
        tx.commit().await.unwrap();
        secret
    }

    async fn current_key(&self) -> keys::ServerKey {
        let mut conn = self.conn().await;
        keys::current_key(&mut conn, &self.secrets, self.server)
            .await
            .unwrap()
    }

    async fn open(&self, destination: Uuid) -> Result<Credentials, BackupError> {
        let mut conn = self.conn().await;
        store::open_credentials(&mut conn, &self.secrets, destination).await
    }

    /// Jeu manuel et element de la base `database` sur la destination
    /// `destination`, avec la cle courante du serveur.
    async fn add_item(&self, destination: Uuid, database: Uuid) -> Uuid {
        let key = {
            let mut conn = self.conn().await;
            keys::current_key(&mut conn, &self.secrets, self.server)
                .await
                .unwrap()
        };
        let set = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO backup_sets (id, server_id, kind, retention_days, expires_at) \
             VALUES ($1, $2, 'manual', 7, now() + interval '7 days')",
        )
        .bind(set)
        .bind(self.server)
        .execute(&self.db)
        .await
        .unwrap();
        let item = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO backup_items (id, set_id, server_id, destination_id, database_id, \
                                       source, source_name, engine, key_id) \
             VALUES ($1, $2, $3, $4, $5, 'database', 'main', 'redis', $6)",
        )
        .bind(item)
        .bind(set)
        .bind(self.server)
        .bind(destination)
        .bind(database)
        .bind(key.id)
        .execute(&self.db)
        .await
        .unwrap();
        item
    }
}

/// Destination S3 complete (deux cles aleatoires).
fn s3(endpoint: &str, bucket: &str) -> NewDestination {
    NewDestination {
        provider: Provider::S3,
        endpoint: endpoint.into(),
        region: "fr-par".into(),
        bucket: bucket.into(),
        prefix: String::new(),
        path_style: true,
        access_key: Some(random_key(20)),
        secret_key: Some(random_key(40)),
        quota_gb: None,
    }
}

fn without_keys(mut new: NewDestination) -> NewDestination {
    new.access_key = None;
    new.secret_key = None;
    new
}

#[tokio::test]
async fn credentials_are_sealed_and_write_only() {
    let ctx = Ctx::new().await;
    let new = s3("https://s3.fr-par.scw.cloud", "ciphera-backups");
    let access = new.access_key.clone().unwrap();
    let secret = new.secret_key.clone().unwrap();
    let id = ctx.set(new).await.unwrap();

    let view = {
        let mut conn = ctx.conn().await;
        store::destination(&mut conn, ctx.server)
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(view.id, id);
    assert_eq!(view.endpoint, "https://s3.fr-par.scw.cloud");
    assert_eq!(view.bucket, "ciphera-backups");
    assert_eq!(view.provider, Provider::S3);
    assert!(view.verified_at.is_none());
    // Seul l'indice sort : les 4 derniers caracteres de la cle d'acces.
    assert!(view.access_key_hint == access[access.len() - 4..]);
    let shown = format!("{view:?}");
    assert!(!shown.contains(access.as_str()) && !shown.contains(secret.as_str()));

    // En base, aucun clair.
    let (a, s): (Vec<u8>, Vec<u8>) = sqlx::query_as(
        "SELECT access_key_sealed, secret_key_sealed FROM backup_destinations WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    for sealed in [&a, &s] {
        for clear in [access.as_bytes(), secret.as_bytes()] {
            assert!(!sealed.windows(clear.len()).any(|w| w == clear));
        }
    }

    let creds = ctx.open(id).await.unwrap();
    assert!(creds.access_key.as_str() == access.as_str());
    assert!(creds.secret_key.as_str() == secret.as_str());

    // Chiffres echanges entre colonnes : illisibles.
    sqlx::query(
        "UPDATE backup_destinations SET access_key_sealed = secret_key_sealed, \
                                        secret_key_sealed = access_key_sealed WHERE id = $1",
    )
    .bind(id)
    .execute(&ctx.db)
    .await
    .unwrap();
    assert!(matches!(ctx.open(id).await, Err(BackupError::Seal)));
    assert!(matches!(
        ctx.open(Uuid::new_v4()).await,
        Err(BackupError::NotFound)
    ));
}

#[tokio::test]
async fn changing_endpoint_or_bucket_requires_both_keys() {
    let ctx = Ctx::new().await;
    let first = s3("https://s3.fr-par.scw.cloud", "ciphera-backups");
    let access = first.access_key.clone().unwrap();
    let id = ctx.set(first.clone()).await.unwrap();

    // Endpoint change sans cles.
    let moved = without_keys(s3("https://s3.nl-ams.scw.cloud", "ciphera-backups"));
    assert!(matches!(
        ctx.set(moved).await,
        Err(BackupError::CredentialsRequired)
    ));
    // Bucket change avec une seule cle.
    let mut half = s3("https://s3.fr-par.scw.cloud", "other-bucket");
    half.secret_key = None;
    assert!(matches!(
        ctx.set(half).await,
        Err(BackupError::CredentialsRequired)
    ));
    // Fournisseur change sans cles.
    let mut supa = without_keys(s3(
        &shared::backups::supabase_endpoint("abcdefghij0123456789").unwrap(),
        "ciphera-backups",
    ));
    supa.provider = Provider::Supabase;
    assert!(matches!(
        ctx.set(supa).await,
        Err(BackupError::CredentialsRequired)
    ));
    // Une seule cle sur la meme destination : refusee aussi.
    let mut one = without_keys(first.clone());
    one.access_key = Some(random_key(20));
    assert!(matches!(
        ctx.set(one).await,
        Err(BackupError::CredentialsRequired)
    ));

    // Region et quota : en place, sans cles.
    let mut tuned = without_keys(first.clone());
    tuned.region = "nl-ams".into();
    tuned.quota_gb = Some(50);
    assert_eq!(ctx.set(tuned).await.unwrap(), id);
    let view = {
        let mut conn = ctx.conn().await;
        store::destination(&mut conn, ctx.server)
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        (view.id, view.region.as_str(), view.quota_gb),
        (id, "nl-ams", Some(50))
    );
    // Les cles d'origine restent.
    assert!(ctx.open(id).await.unwrap().access_key.as_str() == access.as_str());
    let lines: i64 = sqlx::query_scalar("SELECT count(*) FROM backup_destinations")
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(lines, 1);

    // Champs invalides.
    let mut bad = first.clone();
    bad.bucket = "a..b".into();
    assert!(matches!(
        ctx.set(bad).await,
        Err(BackupError::Invalid(Field::Bucket))
    ));
    let mut bad = first.clone();
    bad.prefix = "no-slash".into();
    assert!(matches!(
        ctx.set(bad).await,
        Err(BackupError::Invalid(Field::Prefix))
    ));
    let mut bad = first;
    bad.quota_gb = Some(0);
    assert!(matches!(
        ctx.set(bad).await,
        Err(BackupError::Invalid(Field::Quota))
    ));
}

#[tokio::test]
async fn private_endpoint_refused_unless_allowed() {
    let ctx = Ctx::new().await;
    assert!(matches!(
        ctx.set_on(ctx.server, s3("https://10.0.0.5", "ciphera-backups"), false)
            .await,
        Err(BackupError::InvalidDestination(EndpointError::Private))
    ));
    assert!(matches!(
        ctx.set_on(
            ctx.server,
            s3("http://s3.example.com", "ciphera-backups"),
            false
        )
        .await,
        Err(BackupError::InvalidDestination(EndpointError::Scheme))
    ));
    // Le bouclage reste refuse, meme admis en prive.
    assert!(matches!(
        ctx.set_on(
            ctx.server,
            s3("https://127.0.0.1:9000", "ciphera-backups"),
            true
        )
        .await,
        Err(BackupError::InvalidDestination(EndpointError::Private))
    ));
    let id = ctx
        .set_on(
            ctx.server,
            s3("http://192.168.1.10:9000", "ciphera-backups"),
            true,
        )
        .await
        .unwrap();
    let view = {
        let mut conn = ctx.conn().await;
        store::destination(&mut conn, ctx.server)
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        (view.id, view.endpoint.as_str()),
        (id, "http://192.168.1.10:9000")
    );
    // Serveur inconnu.
    assert!(matches!(
        ctx.set_on(
            Uuid::new_v4(),
            s3("https://s3.example.com", "ciphera-backups"),
            false
        )
        .await,
        Err(BackupError::NotFound)
    ));
}

#[tokio::test]
async fn new_endpoint_rotates_the_server_key() {
    let ctx = Ctx::new().await;
    ctx.set(s3("https://s3.fr-par.scw.cloud", "ciphera-backups"))
        .await
        .unwrap();
    let mut conn = ctx.conn().await;
    let k1 = keys::current_key(&mut conn, &ctx.secrets, ctx.server)
        .await
        .unwrap();
    // Sans changement, la cle reste.
    let again = keys::current_key(&mut conn, &ctx.secrets, ctx.server)
        .await
        .unwrap();
    assert_eq!(again, k1);
    drop(conn);

    ctx.set(s3("https://s3.nl-ams.scw.cloud", "ciphera-backups"))
        .await
        .unwrap();
    let mut conn = ctx.conn().await;
    let k2 = keys::current_key(&mut conn, &ctx.secrets, ctx.server)
        .await
        .unwrap();
    assert_ne!(k2.id, k1.id);
    assert_ne!(k2.recipient, k1.recipient);
    let retired: bool =
        sqlx::query_scalar("SELECT retired_at IS NOT NULL FROM backup_keys WHERE id = $1")
            .bind(k1.id)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert!(retired);
    // L'ancienne cle reste lisible.
    let identity = keys::open_identity(&mut conn, &ctx.secrets, k1.id)
        .await
        .unwrap();
    let parsed = age::x25519::Identity::from_str(identity.as_str()).unwrap();
    assert_eq!(parsed.to_public().to_string(), k1.recipient);

    // Rotation explicite : nouvelle cle courante.
    let k3 = ctx.rotate().await;
    assert_ne!(k3.id, k2.id);
    let current: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM backup_keys WHERE server_id = $1 AND retired_at IS NULL",
    )
    .bind(ctx.server)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!(current, 1);
}

#[tokio::test]
async fn new_bucket_keeps_old_items_on_old_destination() {
    let ctx = Ctx::new().await;
    let first = s3("https://s3.fr-par.scw.cloud", "ciphera-backups");
    let old_access = first.access_key.clone().unwrap();
    let d1 = ctx.set(first).await.unwrap();
    let database = add_database(&ctx.db, ctx.server, "main").await;
    let item = ctx.add_item(d1, database).await;

    let d2 = ctx
        .set(s3("https://s3.fr-par.scw.cloud", "new-bucket"))
        .await
        .unwrap();
    assert_ne!(d2, d1);
    let on: Uuid = sqlx::query_scalar("SELECT destination_id FROM backup_items WHERE id = $1")
        .bind(item)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(on, d1);
    let retired: bool =
        sqlx::query_scalar("SELECT retired_at IS NOT NULL FROM backup_destinations WHERE id = $1")
            .bind(d1)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert!(retired);
    // L'ancienne destination s'ouvre encore, avec ses cles.
    assert!(ctx.open(d1).await.unwrap().access_key.as_str() == old_access.as_str());
    let current: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM backup_destinations WHERE server_id = $1 AND retired_at IS NULL",
    )
    .bind(ctx.server)
    .fetch_all(&ctx.db)
    .await
    .unwrap();
    assert_eq!(current, [d2]);
    let mut conn = ctx.conn().await;
    let view = store::destination(&mut conn, ctx.server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((view.id, view.bucket.as_str()), (d2, "new-bucket"));
}

#[tokio::test]
async fn removed_destination_keeps_items_restorable() {
    let ctx = Ctx::new().await;
    let d1 = ctx
        .set(s3("https://s3.fr-par.scw.cloud", "ciphera-backups"))
        .await
        .unwrap();
    let database = add_database(&ctx.db, ctx.server, "main").await;
    let item = ctx.add_item(d1, database).await;

    // Un travail tourne : retrait refuse.
    sqlx::query("UPDATE backup_items SET state = 'running' WHERE id = $1")
        .bind(item)
        .execute(&ctx.db)
        .await
        .unwrap();
    let mut conn = ctx.conn().await;
    assert!(matches!(
        ctx.remove(ctx.server).await,
        Err(BackupError::Running)
    ));
    sqlx::query(
        "UPDATE backup_items SET state = 'ok', size_bytes = 1, \
                sha256 = decode(repeat('ab', 32), 'hex') WHERE id = $1",
    )
    .bind(item)
    .execute(&ctx.db)
    .await
    .unwrap();

    // Une restauration en verification ou en application tourne aussi ;
    // en file ou close, elle ne bloque pas.
    let restore = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO restores (id, item_id, server_id, target_database_id, state) \
         VALUES ($1, $2, $3, $4, 'verifying')",
    )
    .bind(restore)
    .bind(item)
    .bind(ctx.server)
    .bind(database)
    .execute(&ctx.db)
    .await
    .unwrap();
    for (state, refused) in [("verifying", true), ("restoring", true), ("queued", false)] {
        sqlx::query("UPDATE restores SET state = $2 WHERE id = $1")
            .bind(restore)
            .bind(state)
            .execute(&ctx.db)
            .await
            .unwrap();
        let mut tx = ctx.db.begin().await.unwrap();
        let outcome = store::remove_destination(&mut tx, ctx.server, ctx.actor).await;
        assert_eq!(
            matches!(outcome, Err(BackupError::Running)),
            refused,
            "restauration {state}"
        );
        // Retrait annule : la destination reste courante.
        tx.rollback().await.unwrap();
    }
    sqlx::query("UPDATE restores SET state = 'failed' WHERE id = $1")
        .bind(restore)
        .execute(&ctx.db)
        .await
        .unwrap();

    ctx.remove(ctx.server).await.unwrap();
    let by: Option<Uuid> =
        sqlx::query_scalar("SELECT updated_by FROM backup_destinations WHERE id = $1")
            .bind(d1)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(by, Some(ctx.actor));
    assert!(
        store::destination(&mut conn, ctx.server)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        ctx.remove(ctx.server).await,
        Err(BackupError::NoDestination)
    ));
    let kept: bool =
        sqlx::query_scalar("SELECT retired_at IS NOT NULL FROM backup_destinations WHERE id = $1")
            .bind(d1)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert!(kept, "destination retiree supprimee");
    drop(conn);
    assert!(ctx.open(d1).await.is_ok());

    // Element vivant : rien n'est efface.
    let mut conn = ctx.conn().await;
    assert_eq!(store::purge_retired(&mut conn).await.unwrap(), 0);
    drop(conn);
    assert!(ctx.open(d1).await.is_ok());

    // Destination retiree sans element, sur un autre serveur : effacee.
    let other = add_server(&ctx.db).await;
    let d_other = ctx
        .set_on(other, s3("https://s3.example.com", "other-bucket"), false)
        .await
        .unwrap();
    let mut conn = ctx.conn().await;
    ctx.remove(other).await.unwrap();
    // Destination courante : jamais effacee.
    let d_current = ctx
        .set_on(
            add_server(&ctx.db).await,
            s3("https://s3.example.com", "current-bucket"),
            false,
        )
        .await
        .unwrap();
    assert_eq!(store::purge_retired(&mut conn).await.unwrap(), 1);
    drop(conn);
    assert!(ctx.open(d_other).await.is_err());
    assert!(ctx.open(d_current).await.is_ok());

    // Element supprime : les cles de la destination sont effacees, la ligne
    // reste (l'element la reference encore).
    sqlx::query("UPDATE backup_items SET deleted_at = now() WHERE id = $1")
        .bind(item)
        .execute(&ctx.db)
        .await
        .unwrap();
    let mut conn = ctx.conn().await;
    assert_eq!(store::purge_retired(&mut conn).await.unwrap(), 1);
    assert_eq!(store::purge_retired(&mut conn).await.unwrap(), 0);
    drop(conn);
    assert!(matches!(
        ctx.open(d1).await,
        Err(BackupError::NoDestination)
    ));
}

#[tokio::test]
async fn identity_opens_only_with_its_label() {
    let ctx = Ctx::new().await;
    let other = add_server(&ctx.db).await;
    let mut conn = ctx.conn().await;
    let a = keys::current_key(&mut conn, &ctx.secrets, ctx.server)
        .await
        .unwrap();
    let b = keys::current_key(&mut conn, &ctx.secrets, other)
        .await
        .unwrap();
    assert!(a.recipient.starts_with("age1"));

    let identity = keys::open_identity(&mut conn, &ctx.secrets, a.id)
        .await
        .unwrap();
    let parsed = age::x25519::Identity::from_str(identity.as_str()).unwrap();
    assert_eq!(parsed.to_public().to_string(), a.recipient);

    // Identite de A recopiee sur la ligne de B : illisible.
    sqlx::query(
        "UPDATE backup_keys SET identity_sealed = \
             (SELECT identity_sealed FROM backup_keys WHERE id = $1) WHERE id = $2",
    )
    .bind(a.id)
    .bind(b.id)
    .execute(&ctx.db)
    .await
    .unwrap();
    assert!(matches!(
        keys::open_identity(&mut conn, &ctx.secrets, b.id).await,
        Err(BackupError::Seal)
    ));
    // Autre coffre : illisible aussi.
    assert!(matches!(
        keys::open_identity(&mut conn, &secret_box(), a.id).await,
        Err(BackupError::Seal)
    ));
    assert!(matches!(
        keys::open_identity(&mut conn, &ctx.secrets, Uuid::new_v4()).await,
        Err(BackupError::NotFound)
    ));
}

#[tokio::test]
async fn recovery_secret_is_returned_once_and_not_stored() {
    let ctx = Ctx::new().await;
    let mut conn = ctx.conn().await;
    assert!(keys::recovery_recipient(&mut conn).await.unwrap().is_none());

    let secret = ctx.recovery().await;
    assert!(secret.starts_with("AGE-SECRET-KEY-1"));
    let (id, recipient) = keys::recovery_recipient(&mut conn).await.unwrap().unwrap();
    assert!(recipient.starts_with("age1"));

    // Seul le destinataire public est en base.
    let row: String =
        sqlx::query_scalar("SELECT r::text FROM backup_recovery_keys r WHERE id = $1")
            .bind(id)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert!(row.contains(&recipient));
    assert!(!row.to_ascii_uppercase().contains("AGE-SECRET-KEY"));

    // Le secret rendu dechiffre un texte chiffre pour ce destinataire.
    let to = age::x25519::Recipient::from_str(&recipient).unwrap();
    let sealed = age::encrypt(&to, b"sauvegarde").unwrap();
    let identity = age::x25519::Identity::from_str(secret.as_str()).unwrap();
    assert_eq!(age::decrypt(&identity, &sealed).unwrap(), b"sauvegarde");
    assert_eq!(
        identity.to_public().to_string(),
        recipient,
        "destinataire de la cle rendue"
    );

    // Nouvelle cle de secours : l'ancienne est retiree.
    let again = ctx.recovery().await;
    assert!(again.as_str() != secret.as_str());
    let (id2, recipient2) = keys::recovery_recipient(&mut conn).await.unwrap().unwrap();
    assert_ne!((id2, recipient2.as_str()), (id, recipient.as_str()));
    let current: i64 =
        sqlx::query_scalar("SELECT count(*) FROM backup_recovery_keys WHERE retired_at IS NULL")
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(current, 1);
}

#[tokio::test]
async fn schedule_defaults_without_row() {
    let ctx = Ctx::new().await;
    let mut conn = ctx.conn().await;
    let s = store::schedule(&mut conn, ctx.server).await.unwrap();
    assert_eq!(
        s,
        Schedule {
            enabled: true,
            frequency: Frequency::Daily,
            hour: 3,
            timezone: "UTC".into(),
            retention_days: 7,
            next_run_at: None,
        }
    );

    let wanted = Schedule {
        enabled: false,
        frequency: Frequency::Weekly,
        hour: 23,
        timezone: "Europe/Zurich".into(),
        retention_days: 30,
        next_run_at: None,
    };
    store::set_schedule(&mut conn, ctx.server, &wanted, ctx.actor)
        .await
        .unwrap();
    assert_eq!(
        store::schedule(&mut conn, ctx.server).await.unwrap(),
        wanted
    );

    for (bad, field) in [
        (
            Schedule {
                hour: 24,
                ..wanted.clone()
            },
            Field::Hour,
        ),
        (
            Schedule {
                retention_days: 8,
                ..wanted.clone()
            },
            Field::Retention,
        ),
        (
            Schedule {
                timezone: "Mars/Olympus".into(),
                ..wanted.clone()
            },
            Field::Timezone,
        ),
        (
            Schedule {
                timezone: "europe/zurich".into(),
                ..wanted.clone()
            },
            Field::Timezone,
        ),
    ] {
        match store::set_schedule(&mut conn, ctx.server, &bad, ctx.actor).await {
            Err(BackupError::Invalid(f)) => assert_eq!(f, field),
            other => panic!("attendu Invalid({field:?}) : {other:?}"),
        }
    }
    assert!(matches!(
        store::set_schedule(&mut conn, Uuid::new_v4(), &wanted, ctx.actor).await,
        Err(BackupError::NotFound)
    ));
}

#[tokio::test]
async fn snapshot_targets_include_disabled_ones() {
    let ctx = Ctx::new().await;
    let on = add_database(&ctx.db, ctx.server, "main").await;
    let off = add_database(&ctx.db, ctx.server, "cache").await;
    let other = add_server(&ctx.db).await;
    let elsewhere = add_database(&ctx.db, other, "elsewhere").await;
    let project = add_project(&ctx.db).await;
    let env_on = add_environment(&ctx.db, project, "production", ctx.server).await;
    let env_off = add_environment(&ctx.db, project, "staging", ctx.server).await;
    let env_elsewhere = add_environment(&ctx.db, project, "preview", other).await;

    let mut conn = ctx.conn().await;
    store::set_target(&mut conn, Target::Database(off), false, false)
        .await
        .unwrap();
    store::set_target(&mut conn, Target::Environment(env_on), true, true)
        .await
        .unwrap();
    store::set_target(&mut conn, Target::Database(elsewhere), true, false)
        .await
        .unwrap();
    store::set_target(&mut conn, Target::Environment(env_elsewhere), true, false)
        .await
        .unwrap();

    let quiesce: bool =
        sqlx::query_scalar("SELECT quiesce FROM environment_backups WHERE environment_id = $1")
            .bind(env_on)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert!(quiesce);

    let mut enabled = store::targets(&mut conn, ctx.server, false).await.unwrap();
    enabled.sort_by_key(|t| format!("{t:?}"));
    let mut want = vec![Target::Database(on), Target::Environment(env_on)];
    want.sort_by_key(|t| format!("{t:?}"));
    assert_eq!(enabled, want);

    let mut all = store::targets(&mut conn, ctx.server, true).await.unwrap();
    all.sort_by_key(|t| format!("{t:?}"));
    let mut want = vec![
        Target::Database(on),
        Target::Database(off),
        Target::Environment(env_on),
        Target::Environment(env_off),
    ];
    want.sort_by_key(|t| format!("{t:?}"));
    assert_eq!(all, want);

    // Cibles inconnues.
    assert!(matches!(
        store::set_target(&mut conn, Target::Database(Uuid::new_v4()), true, false).await,
        Err(BackupError::NotFound)
    ));
    assert!(matches!(
        store::set_target(&mut conn, Target::Environment(Uuid::new_v4()), true, false).await,
        Err(BackupError::NotFound)
    ));
}

#[tokio::test]
async fn debug_of_credentials_and_new_destination_is_masked() {
    let new = s3("https://s3.fr-par.scw.cloud", "ciphera-backups");
    let access = new.access_key.clone().unwrap();
    let secret = new.secret_key.clone().unwrap();
    let shown = format!("{new:?}");
    assert!(!shown.contains(access.as_str()));
    assert!(!shown.contains(secret.as_str()));
    assert!(shown.contains("ciphera-backups"));

    let creds = Credentials {
        access_key: access.clone(),
        secret_key: secret.clone(),
    };
    let shown = format!("{creds:?}");
    assert!(!shown.contains(access.as_str()));
    assert!(!shown.contains(secret.as_str()));
}

#[tokio::test]
async fn access_key_hint_needs_twelve_characters() {
    let ctx = Ctx::new().await;
    let hint = |server: Uuid| {
        let db = ctx.db.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT access_key_hint FROM backup_destinations \
                 WHERE server_id = $1 AND retired_at IS NULL",
            )
            .bind(server)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    let mut short = s3("https://s3.example.com", "ciphera-backups");
    short.access_key = Some(random_key(11));
    ctx.set(short).await.unwrap();
    assert!(hint(ctx.server).await.is_empty(), "indice d'une cle de 11");

    let other = add_server(&ctx.db).await;
    let mut long = s3("https://s3.example.com", "ciphera-backups");
    let access = random_key(12);
    long.access_key = Some(access.clone());
    ctx.set_on(other, long, false).await.unwrap();
    assert!(hint(other).await == access[8..], "indice d'une cle de 12");
}

#[tokio::test]
async fn keys_replaced_in_place_keep_the_server_key() {
    let ctx = Ctx::new().await;
    let first = s3("https://s3.fr-par.scw.cloud", "ciphera-backups");
    let id = ctx.set(first.clone()).await.unwrap();
    let key = ctx.current_key().await;
    sqlx::query("UPDATE backup_destinations SET verified_at = now() WHERE id = $1")
        .bind(id)
        .execute(&ctx.db)
        .await
        .unwrap();

    let mut replaced = first;
    let access = random_key(24);
    let secret = random_key(40);
    replaced.access_key = Some(access.clone());
    replaced.secret_key = Some(secret.clone());
    assert_eq!(ctx.set(replaced).await.unwrap(), id);

    let creds = ctx.open(id).await.unwrap();
    assert!(creds.access_key.as_str() == access.as_str());
    assert!(creds.secret_key.as_str() == secret.as_str());
    let view = {
        let mut conn = ctx.conn().await;
        store::destination(&mut conn, ctx.server)
            .await
            .unwrap()
            .unwrap()
    };
    assert!(view.access_key_hint == access[access.len() - 4..]);
    assert!(view.verified_at.is_none(), "verification gardee");
    // Memes endpoint et bucket : la cle age du serveur ne change pas.
    assert_eq!(ctx.current_key().await, key);
}

#[tokio::test]
async fn supabase_preset_is_enforced() {
    let ctx = Ctx::new().await;
    let mut wrong = s3("https://s3.example.com", "ciphera-backups");
    wrong.provider = Provider::Supabase;
    assert!(matches!(
        ctx.set(wrong).await,
        Err(BackupError::InvalidDestination(_))
    ));

    let mut supa = s3(
        &shared::backups::supabase_endpoint("abcdefghij0123456789").unwrap(),
        "ciphera-backups",
    );
    supa.provider = Provider::Supabase;
    supa.path_style = false;
    ctx.set(supa).await.unwrap();
    let mut conn = ctx.conn().await;
    let view = store::destination(&mut conn, ctx.server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(view.provider, Provider::Supabase);
    assert!(view.path_style, "Supabase en style de chemin");
}

#[tokio::test]
async fn server_lock_holds_until_commit() {
    let ctx = Ctx::new().await;
    let mut t1 = ctx.db.begin().await.unwrap();
    store::lock_server(&mut t1, ctx.server).await.unwrap();

    // T2 : meme serveur, verrou tenu par T1 : echec au bout du delai.
    let mut t2 = ctx.db.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '200ms'")
        .execute(&mut *t2)
        .await
        .unwrap();
    let blocked = store::set_destination(
        &mut t2,
        &ctx.secrets,
        ctx.server,
        s3("https://s3.example.com", "ciphera-backups"),
        false,
        ctx.actor,
    )
    .await;
    match blocked {
        Err(BackupError::Db(e)) => assert_eq!(
            e.as_database_error().and_then(|d| d.code()).as_deref(),
            Some("55P03"),
            "lock_not_available attendu"
        ),
        other => panic!("verrou contourne : {other:?}"),
    }
    t2.rollback().await.unwrap();

    // Autre serveur : aucun blocage.
    let other = add_server(&ctx.db).await;
    let mut t3 = ctx.db.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '200ms'")
        .execute(&mut *t3)
        .await
        .unwrap();
    store::lock_server(&mut t3, other).await.unwrap();
    t3.rollback().await.unwrap();

    // T1 valide : le verrou est rendu.
    t1.commit().await.unwrap();
    ctx.set(s3("https://s3.example.com", "ciphera-backups"))
        .await
        .unwrap();
}

#[tokio::test]
async fn targets_skip_stopped_databases_and_place_unplaced_environments() {
    let ctx = Ctx::new().await;
    let local = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, 'local', 'local', 'control', $1::text)",
    )
    .bind(local)
    .execute(&ctx.db)
    .await
    .unwrap();
    let running = add_database(&ctx.db, local, "main").await;
    for (name, state) in [("creating-db", "creating"), ("failed-db", "failed")] {
        let id = add_database(&ctx.db, local, name).await;
        sqlx::query("UPDATE databases SET state = $2 WHERE id = $1")
            .bind(id)
            .bind(state)
            .execute(&ctx.db)
            .await
            .unwrap();
    }
    let project = add_project(&ctx.db).await;
    // Environnement d'avant la v0.2, encore sans serveur : serveur local.
    let unplaced = Uuid::new_v4();
    sqlx::query("INSERT INTO environments (id, project_id, name) VALUES ($1, $2, 'production')")
        .bind(unplaced)
        .bind(project)
        .execute(&ctx.db)
        .await
        .unwrap();

    let mut conn = ctx.conn().await;
    let all = store::targets(&mut conn, local, true).await.unwrap();
    assert_eq!(
        all,
        [Target::Database(running), Target::Environment(unplaced)]
    );
    // Il ne compte pas pour un serveur distant.
    let remote = store::targets(&mut conn, ctx.server, true).await.unwrap();
    assert!(remote.is_empty());
}
