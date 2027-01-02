//! Migration 0056 : sauvegardes et restauration (v0.2, tranche 4). Migration
//! additive : tables nouvelles et colonne `databases.backups_enabled` ; les
//! bases existantes restent intactes et sont sauvegardees par defaut.

mod common;

use sqlx::PgPool;
use uuid::Uuid;

/// Image de forme valide pour les contraintes SQL (aucune image n'est tiree).
const IMAGE: &str = "docker.io/library/redis:8@sha256:0000000000000000000000000000000000000000000000000000000000000000";

/// Colonnes (table, colonne, type, defaut) du schema `public`, triees.
async fn columns(db: &PgPool) -> Vec<(String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT table_name::text, column_name::text, data_type::text, column_default::text \
         FROM information_schema.columns WHERE table_schema = 'public' \
         ORDER BY table_name, column_name",
    )
    .fetch_all(db)
    .await
    .unwrap()
}

/// Contraintes du schema `public` (table, nom, definition), triees. Sans les
/// `NOT NULL` (dans `pg_constraint` depuis PostgreSQL 18), deja vus par
/// [`columns`].
async fn constraints(db: &PgPool) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT c.conrelid::regclass::text, c.conname::text, pg_get_constraintdef(c.oid) \
         FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace \
         WHERE n.nspname = 'public' AND c.contype <> 'n' ORDER BY 1, 2",
    )
    .fetch_all(db)
    .await
    .unwrap()
}

/// Index du schema `public` (nom, definition), tries.
async fn indexes(db: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT indexname::text, indexdef::text FROM pg_indexes \
         WHERE schemaname = 'public' ORDER BY indexname",
    )
    .fetch_all(db)
    .await
    .unwrap()
}

async fn add_server(db: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, $2, 'remote', 'node', $1::text)",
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

fn recipient() -> String {
    age::x25519::Identity::generate().to_public().to_string()
}

/// Destination et cle courantes du serveur (chiffres factices : seules les
/// contraintes SQL sont verifiees ici).
async fn add_destination_and_key(db: &PgPool, server: Uuid) -> (Uuid, Uuid) {
    let (dest, key) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO backup_destinations (id, server_id, provider, endpoint, region, bucket, \
                                          access_key_sealed, secret_key_sealed, access_key_hint) \
         VALUES ($1, $2, 's3', 'https://s3.example.com', 'fr-par', 'ciphera-test', \
                 '\\x01', '\\x01', 'ABCD')",
    )
    .bind(dest)
    .bind(server)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO backup_keys (id, server_id, recipient, identity_sealed) \
         VALUES ($1, $2, $3, '\\x01')",
    )
    .bind(key)
    .bind(server)
    .bind(recipient())
    .execute(db)
    .await
    .unwrap();
    (dest, key)
}

async fn add_set(db: &PgPool, server: Uuid, kind: &str, due: Option<i64>) -> sqlx::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO backup_sets (id, server_id, kind, retention_days, due_at, expires_at) \
         VALUES ($1, $2, $3, 7, to_timestamp($4), now() + interval '7 days')",
    )
    .bind(id)
    .bind(server)
    .bind(kind)
    .bind(due.map(|s| s as f64))
    .execute(db)
    .await
    .map(|_| id)
}

struct Fixture {
    db: PgPool,
    _pg: common::TestDb,
    server: Uuid,
    database: Uuid,
    item: Uuid,
}

/// Base entierement migree : serveur, base, destination, cle, un jeu et un
/// element reussi de la base.
async fn fixture() -> Fixture {
    let (db, pg) = common::database().await;
    let server = add_server(&db).await;
    let database = add_database(&db, server, "main").await;
    let (dest, key) = add_destination_and_key(&db, server).await;
    let set = add_set(&db, server, "manual", None).await.unwrap();
    let item = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO backup_items (id, set_id, server_id, destination_id, database_id, source, \
                                   source_name, engine, engine_version, key_id, state, \
                                   size_bytes, sha256) \
         VALUES ($1, $2, $3, $4, $5, 'database', 'main', 'redis', '8', $6, 'ok', 10, \
                 decode(repeat('ab', 32), 'hex'))",
    )
    .bind(item)
    .bind(set)
    .bind(server)
    .bind(dest)
    .bind(database)
    .bind(key)
    .execute(&db)
    .await
    .unwrap();
    Fixture {
        db,
        _pg: pg,
        server,
        database,
        item,
    }
}

#[tokio::test]
async fn migration_0056_is_additive() {
    let (db, _pg) = common::bare_database().await;
    let mut before = sqlx::migrate!("./migrations");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < 56)
        .cloned()
        .collect();
    before.run(&db).await.expect("migrations jusqu'a 0055");
    let server = add_server(&db).await;
    add_database(&db, server, "cache").await;
    add_database(&db, server, "main").await;
    let (cols_before, idx_before) = (columns(&db).await, indexes(&db).await);
    let cons_before = constraints(&db).await;

    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .expect("migration 0056");

    // Bases existantes : sauvegardees par defaut.
    let enabled: Vec<bool> =
        sqlx::query_scalar("SELECT backups_enabled FROM databases ORDER BY name")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(enabled, [true, true]);

    // Aucune autre table touchee : toute colonne d'avant est intacte, et la
    // seule colonne ajoutee a une table existante est `backups_enabled`.
    let new_tables = [
        "backup_destinations",
        "backup_items",
        "backup_keys",
        "backup_recovery_keys",
        "backup_schedules",
        "backup_sets",
        "environment_backups",
        "restores",
    ];
    let cols_after = columns(&db).await;
    for c in &cols_before {
        assert!(cols_after.contains(c), "colonne modifiee : {}.{}", c.0, c.1);
    }
    let added: Vec<(String, String)> = cols_after
        .iter()
        .filter(|c| !cols_before.contains(c) && !new_tables.contains(&c.0.as_str()))
        .map(|c| (c.0.clone(), c.1.clone()))
        .collect();
    assert_eq!(added, [("databases".into(), "backups_enabled".into())]);
    let idx_after = indexes(&db).await;
    for i in &idx_before {
        assert!(idx_after.contains(i), "index modifie : {}", i.0);
    }
    // Contraintes : celles d'avant intactes ; les nouvelles ne portent que
    // sur les tables nouvelles.
    let cons_after = constraints(&db).await;
    for c in &cons_before {
        assert!(
            cons_after.contains(c),
            "contrainte modifiee : {}.{}",
            c.0,
            c.1
        );
    }
    for c in cons_after.iter().filter(|c| !cons_before.contains(c)) {
        assert!(
            new_tables.contains(&c.0.as_str()),
            "contrainte ajoutee a une table existante : {}.{}",
            c.0,
            c.1
        );
    }

    // Une base neuve est sauvegardee par defaut.
    let fresh = add_database(&db, server, "fresh").await;
    let on: bool = sqlx::query_scalar("SELECT backups_enabled FROM databases WHERE id = $1")
        .bind(fresh)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(on);
}

#[tokio::test]
async fn one_schedule_set_per_due_time() {
    let f = fixture().await;
    let due = 1_800_000_000;
    add_set(&f.db, f.server, "schedule", Some(due))
        .await
        .unwrap();
    assert!(
        add_set(&f.db, f.server, "schedule", Some(due))
            .await
            .is_err(),
        "deux jeux planifies pour la meme echeance"
    );
    // Autre echeance, autre serveur, ou jeu manuel : admis.
    add_set(&f.db, f.server, "schedule", Some(due + 3600))
        .await
        .unwrap();
    let other = add_server(&f.db).await;
    add_set(&f.db, other, "schedule", Some(due)).await.unwrap();
    add_set(&f.db, f.server, "manual", None).await.unwrap();
    // Une echeance si et seulement si le jeu est planifie.
    assert!(
        add_set(&f.db, f.server, "manual", Some(due)).await.is_err(),
        "jeu manuel avec une echeance"
    );
    assert!(
        add_set(&f.db, f.server, "schedule", None).await.is_err(),
        "jeu planifie sans echeance"
    );
    // Retention hors des choix : refusee.
    let refused = sqlx::query(
        "INSERT INTO backup_sets (id, server_id, kind, retention_days, expires_at) \
         VALUES ($1, $2, 'manual', 8, now())",
    )
    .bind(Uuid::new_v4())
    .bind(f.server)
    .execute(&f.db)
    .await;
    assert!(refused.is_err(), "retention de 8 jours acceptee");
}

async fn add_restore(f: &Fixture, state: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO restores (id, item_id, server_id, target_database_id, state) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(f.item)
    .bind(f.server)
    .bind(f.database)
    .bind(state)
    .execute(&f.db)
    .await
    .map(|_| ())
}

#[tokio::test]
async fn one_open_restore_per_target() {
    let f = fixture().await;
    add_restore(&f, "ok").await.unwrap();
    add_restore(&f, "failed").await.unwrap();
    add_restore(&f, "verifying").await.unwrap();
    for state in ["queued", "safety", "verifying", "restoring"] {
        assert!(
            add_restore(&f, state).await.is_err(),
            "deuxieme restauration ouverte acceptee ({state})"
        );
    }
    // Close, la suivante passe.
    sqlx::query("UPDATE restores SET state = 'ok' WHERE state = 'verifying'")
        .execute(&f.db)
        .await
        .unwrap();
    add_restore(&f, "queued").await.unwrap();

    // Une cible, et une seule.
    let both = sqlx::query(
        "INSERT INTO restores (id, item_id, server_id, state) VALUES ($1, $2, $3, 'ok')",
    )
    .bind(Uuid::new_v4())
    .bind(f.item)
    .bind(f.server)
    .execute(&f.db)
    .await;
    assert!(both.is_err(), "restauration sans cible acceptee");
}

#[tokio::test]
async fn ok_item_needs_size_and_digest() {
    let f = fixture().await;
    let (dest, key): (Uuid, Uuid) =
        sqlx::query_as("SELECT destination_id, key_id FROM backup_items WHERE id = $1")
            .bind(f.item)
            .fetch_one(&f.db)
            .await
            .unwrap();
    let set = add_set(&f.db, f.server, "manual", None).await.unwrap();
    let insert = |state: &'static str, size: Option<i64>, digest: Option<Vec<u8>>| {
        let db = f.db.clone();
        async move {
            sqlx::query(
                "INSERT INTO backup_items (id, set_id, server_id, destination_id, source, \
                                           source_name, engine, key_id, state, size_bytes, sha256) \
                 VALUES ($1, $2, $3, $4, 'database', 'main', 'redis', $5, $6, $7, $8)",
            )
            .bind(Uuid::new_v4())
            .bind(set)
            .bind(f.server)
            .bind(dest)
            .bind(key)
            .bind(state)
            .bind(size)
            .bind(digest)
            .execute(&db)
            .await
            .map(|_| ())
        }
    };
    assert!(
        insert("ok", None, None).await.is_err(),
        "ok sans taille ni empreinte"
    );
    assert!(
        insert("ok", Some(1), None).await.is_err(),
        "ok sans empreinte"
    );
    assert!(
        insert("ok", None, Some(vec![1; 32])).await.is_err(),
        "ok sans taille"
    );
    assert!(
        insert("ok", Some(1), Some(vec![1; 31])).await.is_err(),
        "empreinte de 31 octets"
    );
    insert("ok", Some(1), Some(vec![1; 32])).await.unwrap();
    insert("queued", None, None).await.unwrap();
    insert("failed", None, None).await.unwrap();

    // Moteur present si et seulement si la source est une base.
    let env_with_engine = sqlx::query(
        "INSERT INTO backup_items (id, set_id, server_id, destination_id, source, source_name, \
                                   engine, key_id) \
         VALUES ($1, $2, $3, $4, 'environment', 'web', 'redis', $5)",
    )
    .bind(Uuid::new_v4())
    .bind(set)
    .bind(f.server)
    .bind(dest)
    .bind(key)
    .execute(&f.db)
    .await;
    assert!(
        env_with_engine.is_err(),
        "environnement avec un moteur accepte"
    );
}

#[tokio::test]
async fn current_key_is_unique_per_server() {
    let f = fixture().await;
    let insert = |server: Uuid, retired: bool| {
        let db = f.db.clone();
        async move {
            sqlx::query(
                "INSERT INTO backup_keys (id, server_id, recipient, identity_sealed, retired_at) \
                 VALUES ($1, $2, $3, '\\x01', CASE WHEN $4 THEN now() ELSE NULL END)",
            )
            .bind(Uuid::new_v4())
            .bind(server)
            .bind(recipient())
            .bind(retired)
            .execute(&db)
            .await
            .map(|_| ())
        }
    };
    // La fixture a deja une cle courante.
    assert!(
        insert(f.server, false).await.is_err(),
        "deux cles courantes"
    );
    insert(f.server, true).await.unwrap();
    insert(f.server, true).await.unwrap();
    let other = add_server(&f.db).await;
    insert(other, false).await.unwrap();

    // Destinataire hors de la forme age : refuse.
    let bad = sqlx::query(
        "INSERT INTO backup_keys (id, server_id, recipient, identity_sealed) \
         VALUES ($1, $2, 'age1short', '\\x01')",
    )
    .bind(Uuid::new_v4())
    .bind(add_server(&f.db).await)
    .execute(&f.db)
    .await;
    assert!(bad.is_err(), "destinataire invalide accepte");

    // Une seule destination courante et une seule cle de secours courante.
    let dest = sqlx::query(
        "INSERT INTO backup_destinations (id, server_id, provider, endpoint, region, bucket, \
                                          access_key_sealed, secret_key_sealed, access_key_hint) \
         VALUES ($1, $2, 's3', 'https://s3.example.com', 'fr-par', 'other-bucket', \
                 '\\x01', '\\x01', '')",
    )
    .bind(Uuid::new_v4())
    .bind(f.server)
    .execute(&f.db)
    .await;
    assert!(dest.is_err(), "deux destinations courantes");
    let recovery = |id: Uuid| {
        let db = f.db.clone();
        async move {
            sqlx::query("INSERT INTO backup_recovery_keys (id, recipient) VALUES ($1, $2)")
                .bind(id)
                .bind(recipient())
                .execute(&db)
                .await
                .map(|_| ())
        }
    };
    recovery(Uuid::new_v4()).await.unwrap();
    assert!(
        recovery(Uuid::new_v4()).await.is_err(),
        "deux cles de secours courantes"
    );
}

#[tokio::test]
async fn counters_are_never_negative() {
    let f = fixture().await;
    for sql in [
        "UPDATE backup_items SET size_bytes = -1 WHERE id = $1",
        "UPDATE backup_items SET bytes_done = -1 WHERE id = $1",
    ] {
        let refused = sqlx::query(sql).bind(f.item).execute(&f.db).await;
        assert!(refused.is_err(), "{sql}");
    }
    sqlx::query("INSERT INTO backup_schedules (server_id) VALUES ($1)")
        .bind(f.server)
        .execute(&f.db)
        .await
        .unwrap();
    let refused =
        sqlx::query("UPDATE backup_schedules SET failures_in_row = -1 WHERE server_id = $1")
            .bind(f.server)
            .execute(&f.db)
            .await;
    assert!(refused.is_err(), "echecs negatifs");
    add_restore(&f, "ok").await.unwrap();
    let refused = sqlx::query("UPDATE restores SET bytes_done = -1")
        .execute(&f.db)
        .await;
    assert!(refused.is_err(), "avancement de restauration negatif");
}

#[tokio::test]
async fn deleted_database_keeps_its_items() {
    let f = fixture().await;
    // D15 : les sauvegardes d'une base supprimee restent, sans lien.
    sqlx::query("DELETE FROM databases WHERE id = $1")
        .bind(f.database)
        .execute(&f.db)
        .await
        .unwrap();
    let row: (Option<Uuid>, String) =
        sqlx::query_as("SELECT database_id, state FROM backup_items WHERE id = $1")
            .bind(f.item)
            .fetch_one(&f.db)
            .await
            .unwrap();
    assert_eq!(row, (None, "ok".into()));

    // Destination encore referencee par un element : suppression refusee.
    let refused = sqlx::query(
        "DELETE FROM backup_destinations WHERE id = \
             (SELECT destination_id FROM backup_items WHERE id = $1)",
    )
    .bind(f.item)
    .execute(&f.db)
    .await;
    assert!(refused.is_err(), "destination referencee supprimee");
    // Cle referencee : refusee aussi.
    let refused = sqlx::query(
        "DELETE FROM backup_keys WHERE id = (SELECT key_id FROM backup_items WHERE id = $1)",
    )
    .bind(f.item)
    .execute(&f.db)
    .await;
    assert!(refused.is_err(), "cle referencee supprimee");
}
