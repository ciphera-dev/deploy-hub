//! Migration 0046 : serveurs distants (colonnes de `servers`, jetons de
//! jonction, actions serveur, cles SSH). Migration additive : le serveur
//! local deja enregistre reste intact et prend le role `control`.

mod common;

use sqlx::PgPool;
use uuid::Uuid;

/// Applique les migrations jusqu'a 0045, enregistre le serveur local comme
/// `agents::servers::register_local`, puis applique 0046.
async fn migrated_with_local_server() -> (PgPool, common::TestDb, Uuid) {
    let (db, pg) = common::bare_database().await;
    let mut before = sqlx::migrate!("./migrations");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < 46)
        .cloned()
        .collect();
    before.run(&db).await.expect("migrations jusqu'a 0045");
    let local = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, cert_fingerprint) \
         VALUES ($1, 'local', 'local', 'AA:BB')",
    )
    .bind(local)
    .execute(&db)
    .await
    .unwrap();

    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .expect("migration 0046");
    (db, pg, local)
}

async fn add_remote(db: &PgPool, fingerprint: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, 'node-1', 'remote', 'node', $2)",
    )
    .bind(id)
    .bind(fingerprint)
    .execute(db)
    .await
    .unwrap();
    id
}

async fn try_remote(db: &PgPool, name: &str) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, $2, 'remote', 'node', $1::text)",
    )
    .bind(id)
    .bind(name)
    .execute(db)
    .await
    .map(|_| id)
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

async fn count(db: &PgPool, sql: &'static str, id: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn migration_0046_keeps_existing_servers() {
    let (db, _pg, local) = migrated_with_local_server().await;

    #[allow(clippy::type_complexity)]
    let row: (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i32>,
    ) = sqlx::query_as(
        "SELECT name, kind, role, address, hostname, os, kernel, arch, agent_version, \
                proto_version \
         FROM servers WHERE id = $1",
    )
    .bind(local)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "local".into(),
            "local".into(),
            "control".into(),
            None,
            None,
            None,
            None,
            None,
            None,
            None
        )
    );
    let times: (bool, bool) = sqlx::query_as(
        "SELECT last_seen_at IS NULL, draining_at IS NULL FROM servers WHERE id = $1",
    )
    .bind(local)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(times, (true, true));

    // Role : liste fermee, jamais NULL.
    for bad in [
        "UPDATE servers SET role = 'other'",
        "UPDATE servers SET role = NULL",
    ] {
        assert!(sqlx::query(bad).execute(&db).await.is_err(), "{bad}");
    }
    // Un serveur distant porte le role `node`.
    let remote = add_remote(&db, "CC:DD").await;
    let role: String = sqlx::query_scalar("SELECT role FROM servers WHERE id = $1")
        .bind(remote)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(role, "node");
}

#[tokio::test]
async fn join_tokens_are_unique_and_bounded() {
    let (db, _pg, _local) = migrated_with_local_server().await;
    let owner = add_user(&db).await;
    let insert = |hash: Vec<u8>, name: String, server: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query(
                "INSERT INTO join_tokens (id, token_hash, server_name, created_by, expires_at, \
                                          server_id) \
                 VALUES ($1, $2, $3, $4, now() + interval '1 hour', $5)",
            )
            .bind(Uuid::new_v4())
            .bind(hash)
            .bind(name)
            .bind(owner)
            .bind(server)
            .execute(&db)
            .await
        }
    };
    let server = Uuid::new_v4();
    // server_id n'a pas de cle etrangere : la ligne servers n'existe pas encore.
    insert(vec![1; 32], "node-1".into(), server).await.unwrap();
    assert!(
        insert(vec![1; 32], "node-2".into(), Uuid::new_v4())
            .await
            .is_err(),
        "token_hash unique"
    );
    assert!(
        insert(vec![2; 32], "node-2".into(), server).await.is_err(),
        "server_id unique"
    );
    assert!(
        insert(vec![3; 31], "node-3".into(), Uuid::new_v4())
            .await
            .is_err(),
        "SHA-256 seulement"
    );
    assert!(
        insert(vec![4; 32], String::new(), Uuid::new_v4())
            .await
            .is_err(),
        "nom vide"
    );
    assert!(
        insert(vec![5; 32], "n".repeat(65), Uuid::new_v4())
            .await
            .is_err(),
        "nom trop long"
    );
    insert(vec![6; 32], "n".repeat(64), Uuid::new_v4())
        .await
        .unwrap();

    // Le jeton survit a la suppression de son auteur.
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(owner)
        .execute(&db)
        .await
        .unwrap();
    let orphans: i64 =
        sqlx::query_scalar("SELECT count(*) FROM join_tokens WHERE created_by IS NULL")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(orphans, 2);
}

#[tokio::test]
async fn server_ops_are_checked_and_follow_their_server() {
    let (db, _pg, _local) = migrated_with_local_server().await;
    let remote = add_remote(&db, "CC:DD").await;
    let insert = |kind: &'static str, status: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query(
                "INSERT INTO server_ops (id, server_id, kind, status) VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::new_v4())
            .bind(remote)
            .bind(kind)
            .bind(status)
            .execute(&db)
            .await
        }
    };
    for kind in [
        "reboot",
        "system_update",
        "agent_update",
        "ssh_keys",
        "reset_root_password",
        "renew_cert",
    ] {
        insert(kind, "done").await.unwrap();
    }
    for status in ["sent", "refused", "failed", "no_reply"] {
        insert("reboot", status).await.unwrap();
    }
    assert!(insert("shell", "done").await.is_err(), "kind inconnu");
    assert!(insert("reboot", "running").await.is_err(), "status inconnu");
    let long = "x".repeat(4097);
    assert!(
        sqlx::query("UPDATE server_ops SET detail = $1")
            .bind(long)
            .execute(&db)
            .await
            .is_err(),
        "detail borne"
    );

    sqlx::query("DELETE FROM servers WHERE id = $1")
        .bind(remote)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM server_ops WHERE server_id = $1",
            remote
        )
        .await,
        0
    );
}

#[tokio::test]
async fn ssh_keys_are_unique_bounded_and_cascade() {
    let (db, _pg, _local) = migrated_with_local_server().await;
    let remote = add_remote(&db, "CC:DD").await;
    let insert = |name: String, key: String, fingerprint: &'static str| {
        let db = db.clone();
        async move {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO ssh_keys (id, name, public_key, fingerprint) VALUES ($1, $2, $3, $4)",
            )
            .bind(id)
            .bind(name)
            .bind(key)
            .bind(fingerprint)
            .execute(&db)
            .await
            .map(|_| id)
        }
    };
    let key = insert(
        "laptop".into(),
        "ssh-ed25519 AAAA laptop".into(),
        "SHA256:a",
    )
    .await
    .unwrap();
    assert!(
        insert("other".into(), "ssh-ed25519 BBBB".into(), "SHA256:a")
            .await
            .is_err(),
        "empreinte unique"
    );
    assert!(
        insert(String::new(), "ssh-ed25519 CCCC".into(), "SHA256:c")
            .await
            .is_err(),
        "nom vide"
    );
    assert!(
        insert("n".repeat(65), "ssh-ed25519 DDDD".into(), "SHA256:d")
            .await
            .is_err(),
        "nom trop long"
    );
    assert!(
        insert("e".into(), String::new(), "SHA256:e").await.is_err(),
        "cle vide"
    );
    assert!(
        insert("f".into(), "k".repeat(1025), "SHA256:f")
            .await
            .is_err(),
        "cle trop longue"
    );

    sqlx::query("INSERT INTO server_ssh_keys (server_id, key_id) VALUES ($1, $2)")
        .bind(remote)
        .bind(key)
        .execute(&db)
        .await
        .unwrap();
    assert!(
        sqlx::query("INSERT INTO server_ssh_keys (server_id, key_id) VALUES ($1, $2)")
            .bind(remote)
            .bind(key)
            .execute(&db)
            .await
            .is_err(),
        "une seule association par couple"
    );
    // Retirer la cle retire ses associations.
    sqlx::query("DELETE FROM ssh_keys WHERE id = $1")
        .bind(key)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM server_ssh_keys WHERE server_id = $1",
            remote
        )
        .await,
        0
    );

    // Retirer le serveur aussi.
    let key2 = insert("k2".into(), "ssh-ed25519 EEEE".into(), "SHA256:k2")
        .await
        .unwrap();
    sqlx::query("INSERT INTO server_ssh_keys (server_id, key_id) VALUES ($1, $2)")
        .bind(remote)
        .bind(key2)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM servers WHERE id = $1")
        .bind(remote)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM server_ssh_keys WHERE key_id = $1",
            key2
        )
        .await,
        0
    );
}

#[tokio::test]
async fn one_op_in_progress_per_server() {
    let (db, _pg, local) = migrated_with_local_server().await;
    let remote = add_remote(&db, "CC:DD").await;
    let insert = |server: Uuid| {
        let db = db.clone();
        async move {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO server_ops (id, server_id, kind, status) \
                 VALUES ($1, $2, 'reboot', 'sent')",
            )
            .bind(id)
            .bind(server)
            .execute(&db)
            .await
            .map(|_| id)
        }
    };
    let first = insert(remote).await.unwrap();
    assert!(insert(remote).await.is_err(), "seconde action en cours");
    // Un autre serveur n'est pas concerne.
    insert(local).await.unwrap();
    sqlx::query("UPDATE server_ops SET status = 'done', finished_at = now() WHERE id = $1")
        .bind(first)
        .execute(&db)
        .await
        .unwrap();
    insert(remote).await.unwrap();
}

#[tokio::test]
async fn server_names_are_unique_among_active_remote_servers() {
    let (db, _pg, _local) = migrated_with_local_server().await;
    let first = try_remote(&db, "web-1").await.unwrap();
    assert!(try_remote(&db, "web-1").await.is_err(), "meme nom");
    assert!(try_remote(&db, "Web-1").await.is_err(), "casse ignoree");
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(first)
        .execute(&db)
        .await
        .unwrap();
    try_remote(&db, "web-1").await.unwrap();
    // Le serveur local est hors de l'index : `register_local` (ON CONFLICT
    // DO NOTHING) ne peut pas etre bloque par un nom de serveur distant.
    try_remote(&db, "local").await.unwrap();
}

/// Insere un jeton avec des colonnes supplementaires (`cols` et `vals`
/// sont des litteraux des tests).
async fn token_with(db: &PgPool, cols: &str, vals: &str) -> Result<(), sqlx::Error> {
    let id = Uuid::new_v4();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO join_tokens (id, token_hash, server_name, server_id{cols}) \
         VALUES ($1, $2, 'node', $1{vals})"
    )))
    .bind(id)
    // 32 octets distincts par jeton (hachage simule).
    .bind(id.as_bytes().repeat(2))
    .execute(db)
    .await
    .map(|_| ())
}

const SPKI: &str = "AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:\
                    AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89";

#[tokio::test]
async fn join_tokens_are_internally_consistent() {
    let (db, _pg, _local) = migrated_with_local_server().await;
    assert_eq!(SPKI.len(), 95);
    let used = ", expires_at, used_at, spki_sha256";
    let used_vals = format!(", now() + interval '1 hour', now(), '{SPKI}'");

    // Etats valides : en attente, utilise, emis.
    token_with(&db, ", expires_at", ", now() + interval '1 hour'")
        .await
        .unwrap();
    token_with(&db, used, &used_vals).await.unwrap();
    token_with(
        &db,
        &format!("{used}, issued_at, cert_pem"),
        &format!("{used_vals}, now(), 'PEM'"),
    )
    .await
    .unwrap();

    // expires_at > created_at.
    assert!(
        token_with(&db, ", expires_at", ", now()").await.is_err(),
        "expiration au plus tard a la creation"
    );
    // issued_at exige used_at.
    assert!(
        token_with(
            &db,
            ", expires_at, issued_at",
            ", now() + interval '1 hour', now()"
        )
        .await
        .is_err(),
        "emis sans etre utilise"
    );
    // cert_pem exige issued_at.
    assert!(
        token_with(
            &db,
            &format!("{used}, cert_pem"),
            &format!("{used_vals}, 'PEM'")
        )
        .await
        .is_err(),
        "certificat sans emission"
    );
    // spki_sha256 exige used_at.
    assert!(
        token_with(
            &db,
            ", expires_at, spki_sha256",
            &format!(", now() + interval '1 hour', '{SPKI}'")
        )
        .await
        .is_err(),
        "cle liee sans utilisation"
    );
    // Format de pki::fingerprint_sha256 seulement.
    for bad in [
        SPKI.to_lowercase(),
        SPKI.replace(':', ""),
        SPKI[..92].to_string(),
        format!("{SPKI}:AB"),
        SPKI.replacen("AB", "GG", 1),
    ] {
        assert!(
            token_with(
                &db,
                used,
                &format!(", now() + interval '1 hour', now(), '{bad}'")
            )
            .await
            .is_err(),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn deleting_a_user_keeps_its_ops_and_keys() {
    let (db, _pg, _local) = migrated_with_local_server().await;
    let remote = add_remote(&db, "CC:DD").await;
    let user = add_user(&db).await;
    let op = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO server_ops (id, server_id, kind, actor_id, status) \
         VALUES ($1, $2, 'reboot', $3, 'done')",
    )
    .bind(op)
    .bind(remote)
    .bind(user)
    .execute(&db)
    .await
    .unwrap();
    let key = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO ssh_keys (id, name, public_key, fingerprint, created_by) \
         VALUES ($1, 'laptop', 'ssh-ed25519 AAAA', 'SHA256:a', $2)",
    )
    .bind(key)
    .bind(user)
    .execute(&db)
    .await
    .unwrap();

    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(user)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM server_ops WHERE id = $1 AND actor_id IS NULL",
            op
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM ssh_keys WHERE id = $1 AND created_by IS NULL",
            key
        )
        .await,
        1
    );
}
