//! Cles SSH publiques de l'instance (`/api/ssh-keys…`) et depot sur un
//! serveur (`PUT /api/servers/{id}/ssh-keys`) : meme regle que l'assistant
//! root (`shared::ssh_key`), empreinte SHA-256 d'OpenSSH, doublons, options,
//! cle privee collee par erreur, limites (50 par instance, 20 par serveur),
//! ordre `SetSshKeys` signe, association inchangee quand l'envoi est
//! impossible, serveurs a resynchroniser lus avant la suppression.

mod common;

use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::api::{Reply, Req, call};
use control_plane::auth::password;
use control_plane::state::AppState;
use proto::{ControlToAgent, ServerOp};
use serde_json::{Value, json};
use shared::ids::ServerId;
use tokio::sync::mpsc;
use uuid::Uuid;

/// Mot de passe des comptes de test, tire a l'execution.
static PASSWORD: LazyLock<String> = LazyLock::new(|| format!("essai-{}", Uuid::new_v4().simple()));

type Session = (String, String);

async fn login(state: &AppState, role: &str) -> Session {
    let email = format!("{role}-{}@example.com", Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) \
         VALUES ($1, $2, $3, $4, 'Test', now())",
    )
    .bind(Uuid::new_v4())
    .bind(&email)
    .bind(password::hash(&PASSWORD).unwrap())
    .bind(role)
    .execute(&state.db)
    .await
    .unwrap();
    let r = call(
        state,
        "POST",
        "/api/auth/login",
        Req {
            body: Some(json!({ "email": email, "password": PASSWORD.as_str() })),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    (r.token(), r.csrf())
}

async fn send(
    state: &AppState,
    s: &Session,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Reply {
    call(
        state,
        method,
        path,
        Req {
            cookie: Some(&s.0),
            csrf: Some(&s.1),
            body,
            ..Req::default()
        },
    )
    .await
}

/// Serveur distant (role `node`) enregistre en base.
async fn node(state: &AppState) -> ServerId {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, $2, 'remote', 'node', $3)",
    )
    .bind(id)
    .bind(format!("noeud-{}", &id.simple().to_string()[..8]))
    .bind(id.to_string())
    .execute(&state.db)
    .await
    .unwrap();
    ServerId(id)
}

fn ssh_string(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
}

/// Cle ed25519 neuve (32 octets tires au hasard), avec `comment`.
fn ed25519(comment: &str) -> String {
    let mut point = Uuid::new_v4().as_bytes().to_vec();
    point.extend_from_slice(Uuid::new_v4().as_bytes());
    let mut blob = Vec::new();
    ssh_string(&mut blob, b"ssh-ed25519");
    ssh_string(&mut blob, &point);
    format!("ssh-ed25519 {} {comment}", STANDARD.encode(blob))
}

async fn add(state: &AppState, s: &Session, name: &str, key: &str) -> Reply {
    send(
        state,
        s,
        "POST",
        "/api/ssh-keys",
        Some(json!({ "name": name, "public_key": key })),
    )
    .await
}

/// Ajoute une cle ; rend son identifiant.
async fn added(state: &AppState, s: &Session, key: &str) -> Uuid {
    let r = add(state, s, "poste", key).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    Uuid::parse_str(r.json()["id"].as_str().unwrap()).unwrap()
}

async fn assign(state: &AppState, s: &Session, server: ServerId, keys: &[Uuid]) -> Reply {
    send(
        state,
        s,
        "PUT",
        &format!("/api/servers/{}/ssh-keys", server.0),
        Some(json!({ "key_ids": keys, "password": PASSWORD.as_str() })),
    )
    .await
}

/// Cles deposees sur `server` d'apres la base, triees.
async fn assigned(state: &AppState, server: ServerId) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT key_id FROM server_ssh_keys WHERE server_id = $1 ORDER BY key_id")
        .bind(server)
        .fetch_all(&state.db)
        .await
        .unwrap()
}

async fn audits(state: &AppState, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action = $1")
        .bind(action)
        .fetch_one(&state.db)
        .await
        .unwrap()
}

async fn key_count(state: &AppState) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM ssh_keys")
        .fetch_one(&state.db)
        .await
        .unwrap()
}

/// Ordre recu par le faux agent, verifie (signature du panneau) et decode.
fn received(
    state: &AppState,
    rx: &mut mpsc::Receiver<ControlToAgent>,
    server: ServerId,
) -> (Uuid, ServerOp) {
    let msg = rx.try_recv().expect("ordre envoye a l'agent");
    let ControlToAgent::SignedServerOp { signed } = msg else {
        panic!("ordre signe attendu, recu {msg:?}");
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let signer = state.ops_signer.as_ref().unwrap();
    let bytes = shared::opsig::verify(&signer.public_key(), server.0, now, &signed)
        .expect("ordre signe par le panneau, pour ce serveur");
    (signed.op_id, proto::decode_server_op(bytes).unwrap())
}

#[tokio::test]
async fn add_key_stores_fingerprint_and_refuses_duplicate() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let key = ed25519("admin@poste");
    let r = add(&state, &admin, "  Poste de Marie  ", &format!("{key}\n")).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    let v = r.json();
    assert_eq!(v["name"], "Poste de Marie");
    assert_eq!(v["public_key"], key, "retour a la ligne final retire");
    assert_eq!(v["key_type"], "ssh-ed25519");
    assert_eq!(
        v["fingerprint"],
        shared::ssh_key::fingerprint(&key).unwrap(),
        "SHA-256 au format OpenSSH"
    );
    assert!(v["fingerprint"].as_str().unwrap().starts_with("SHA256:"));
    assert!(!v["fingerprint"].as_str().unwrap().contains('='));
    assert_eq!(v["server_ids"], json!([]));
    assert_eq!(audits(&state, "ssh_key.create").await, 1);

    // Meme cle, autre commentaire : meme empreinte, refusee.
    let other_comment = format!("{} autre", key.rsplit_once(' ').unwrap().0);
    let r = add(&state, &admin, "doublon", &other_comment).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "duplicate_key");
    assert_eq!(key_count(&state).await, 1);

    // Liste (lecture : role Viewer).
    let viewer = login(&state, "viewer").await;
    let r = send(&state, &viewer, "GET", "/api/ssh-keys", None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json().as_array().unwrap().len(), 1);
    // Ajout : role Admin des serveurs.
    let r = add(&state, &viewer, "x", &ed25519("c")).await;
    assert_eq!(r.status, 403, "{}", r.raw);
}

#[tokio::test]
async fn key_with_options_is_refused() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let key = ed25519("c");
    for line in [
        format!("command=\"/bin/sh\" {key}"),
        format!("from=\"10.0.0.1\" {key}"),
        format!("restrict {key}"),
        format!("{key}\n{key}"),
        format!("{key}\rcommand=\"x\""),
        format!("{key} \u{202e}tnemmoc"),
        "ssh-dss AAAAB3NzaC1kc3M=".to_string(),
        "ssh-ed25519 pas-du-base64!".to_string(),
    ] {
        let r = add(&state, &admin, "poste", &line).await;
        assert_eq!(r.status, 400, "{line:?} : {}", r.raw);
        assert_eq!(r.code(), "invalid_key", "{line:?}");
    }
    assert_eq!(key_count(&state).await, 0);
}

#[tokio::test]
async fn key_longer_than_1024_bytes_gets_an_explicit_400() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let long = format!("{} {}", ed25519("c"), "a".repeat(1100));
    let r = add(&state, &admin, "poste", &long).await;
    assert_eq!(r.status, 400, "{}", r.raw);
    assert_eq!(r.code(), "key_too_long");
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("1024")
    );
    // Bien plus long que le corps admis : meme reponse.
    let huge = format!("{} {}", ed25519("c"), "a".repeat(40_000));
    let r = add(&state, &admin, "poste", &huge).await;
    assert_eq!(r.status, 400, "{}", r.raw);
    assert_eq!(r.code(), "key_too_long");
    assert_eq!(key_count(&state).await, 0);
}

#[tokio::test]
async fn private_key_pasted_by_mistake_is_refused() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let marker = format!("SECRET{}", Uuid::new_v4().simple());
    // En-tetes construits a l'execution : jamais ecrits tels quels dans le
    // source (detecteurs de secrets).
    const PRIVATE: &str = concat!("PRIV", "ATE KEY");
    let pem = |kind: &str, body: &str| {
        format!("-----BEGIN {kind}{PRIVATE}-----\n{body}\n-----END {kind}{PRIVATE}-----")
    };
    let ed = ed25519("c");
    for private in [
        format!("{}\n", pem("OPENSSH ", &marker)),
        format!("\n  {}", pem("RSA ", &marker)),
        // Plus longue que 1024 octets : reconnue quand meme comme privee.
        pem("OPENSSH ", &format!("{marker}{}", "b".repeat(3000))),
        // BOM ou guillemet en tete (revue M2).
        format!("\u{feff}{}", pem("OPENSSH ", &marker)),
        format!("\"{}\"", pem("OPENSSH ", &marker)),
        // Collee en milieu de ligne, apres une cle publique valide (revue M1).
        format!("{ed} {}", pem("OPENSSH ", &marker).replace('\n', " ")),
        format!("{ed} {}", pem("", &marker).replace('\n', " ")),
    ] {
        let r = add(&state, &admin, "poste", &private).await;
        assert_eq!(r.status, 400, "{}", r.raw);
        assert_eq!(r.code(), "private_key");
        assert!(!r.raw.contains(&marker), "jamais d'echo de la cle privee");
        assert!(!r.raw.contains("BEGIN"), "jamais d'echo de la cle privee");
    }
    assert_eq!(key_count(&state).await, 0);
    let leaked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE detail::text LIKE $1")
            .bind(format!("%{marker}%"))
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(leaked, 0);
}

#[tokio::test]
async fn key_name_is_bounded_and_printable() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    for name in [
        String::new(),
        "   ".to_string(),
        "a".repeat(65),
        "poste\nde Marie".to_string(),
        "poste\u{7}".to_string(),
        "\u{202e}eiraM".to_string(),
    ] {
        let r = add(&state, &admin, &name, &ed25519("c")).await;
        assert_eq!(r.status, 422, "{name:?} : {}", r.raw);
    }
    let r = add(&state, &admin, &"é".repeat(64), &ed25519("c")).await;
    assert_eq!(r.status, 201, "{}", r.raw);
}

#[tokio::test]
async fn instance_holds_at_most_50_keys_even_under_concurrency() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    for _ in 0..45 {
        added(&state, &admin, &ed25519("c")).await;
    }
    // 10 ajouts simultanes pour 5 places.
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let (state, admin) = (state.clone(), admin.clone());
        tasks.spawn(async move { add(&state, &admin, "poste", &ed25519("c")).await });
    }
    let replies = tasks.join_all().await;
    let created = replies.iter().filter(|r| r.status == 201).count();
    assert_eq!(created, 5);
    for r in replies.iter().filter(|r| r.status != 201) {
        assert_eq!(r.status, 409, "{}", r.raw);
        assert_eq!(r.code(), "too_many_keys");
    }
    assert_eq!(key_count(&state).await, 50);
}

#[tokio::test]
async fn assigning_keys_sends_set_ssh_keys() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);
    let k1 = ed25519("un");
    let k2 = ed25519("deux");
    let id1 = added(&state, &owner, &k1).await;
    let id2 = added(&state, &owner, &k2).await;

    // Doublon dans la demande : une seule fois.
    let r = assign(&state, &owner, sid, &[id1, id2, id1]).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let op = Uuid::parse_str(r.json()["op_id"].as_str().unwrap()).unwrap();
    let (sent_id, sent) = received(&state, &mut rx, sid);
    assert_eq!(sent_id, op);
    let ServerOp::SetSshKeys { keys } = sent else {
        panic!("SetSshKeys attendu, recu {sent:?}");
    };
    let mut keys = keys;
    keys.sort();
    let mut want = vec![k1.clone(), k2.clone()];
    want.sort();
    assert_eq!(keys, want, "cles publiques telles qu'enregistrees");
    let mut ids = vec![id1, id2];
    ids.sort();
    assert_eq!(assigned(&state, sid).await, ids);
    let (kind, status): (String, String) =
        sqlx::query_as("SELECT kind, status FROM server_ops WHERE id = $1")
            .bind(op)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!((kind.as_str(), status.as_str()), ("ssh_keys", "sent"));
    assert_eq!(audits(&state, "server.ssh_keys.assign").await, 1);
    assert_eq!(audits(&state, "server.op.ssh_keys").await, 1);

    // La liste montre le serveur de chaque cle.
    let r = send(&state, &owner, "GET", "/api/ssh-keys", None).await;
    for k in r.json().as_array().unwrap() {
        assert_eq!(k["server_ids"], json!([sid.0.to_string()]));
    }

    // Cle inconnue : 422, rien ne change.
    finish(&state, op).await;
    let r = assign(&state, &owner, sid, &[id1, Uuid::new_v4()]).await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "unknown_key");
    assert_eq!(assigned(&state, sid).await, ids);
    assert!(rx.try_recv().is_err());

    // Liste vide : retire toutes les cles du serveur.
    let r = assign(&state, &owner, sid, &[]).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let (_, sent) = received(&state, &mut rx, sid);
    assert_eq!(sent, ServerOp::SetSshKeys { keys: vec![] });
    assert!(assigned(&state, sid).await.is_empty());
}

/// Conclut l'action `op` (comme une issue de l'agent).
async fn finish(state: &AppState, op: Uuid) {
    sqlx::query("UPDATE server_ops SET status = 'done', finished_at = now() WHERE id = $1")
        .bind(op)
        .execute(&state.db)
        .await
        .unwrap();
}

#[tokio::test]
async fn admin_cannot_assign_keys() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let admin = login(&state, "admin").await;
    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);
    let id = added(&state, &owner, &ed25519("c")).await;
    for s in [&admin, &login(&state, "ops").await] {
        let r = assign(&state, s, sid, &[id]).await;
        assert_eq!(r.status, 403, "{}", r.raw);
    }
    assert!(assigned(&state, sid).await.is_empty());
    assert!(rx.try_recv().is_err());
    assert_eq!(audits(&state, "server.ssh_keys.forbidden").await, 1);
}

#[tokio::test]
async fn server_holds_at_most_20_keys() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let _rx = state.agents.attach_channel(sid);
    let mut ids = Vec::new();
    for _ in 0..21 {
        ids.push(added(&state, &owner, &ed25519("c")).await);
    }
    let r = assign(&state, &owner, sid, &ids).await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "too_many_keys");
    let r = assign(&state, &owner, sid, &ids[..20]).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    assert_eq!(assigned(&state, sid).await.len(), 20);
}

/// Une autre action en cours : 409 `op_in_progress`, association et
/// historique inchanges, rien n'est envoye.
#[tokio::test]
async fn op_in_progress_leaves_keys_unchanged() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);
    let a = added(&state, &owner, &ed25519("a")).await;
    let b = added(&state, &owner, &ed25519("b")).await;
    let r = assign(&state, &owner, sid, &[a]).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    received(&state, &mut rx, sid);

    let r = assign(&state, &owner, sid, &[b]).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "op_in_progress");
    assert_eq!(assigned(&state, sid).await, vec![a]);
    assert!(rx.try_recv().is_err());
    let ops: i64 = sqlx::query_scalar("SELECT count(*) FROM server_ops WHERE server_id = $1")
        .bind(sid)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(ops, 1);
    assert_eq!(audits(&state, "server.ssh_keys.assign").await, 1);

    // Course : deux demandes simultanees, une seule passe.
    let op: Uuid = sqlx::query_scalar("SELECT id FROM server_ops WHERE server_id = $1")
        .bind(sid)
        .fetch_one(&state.db)
        .await
        .unwrap();
    finish(&state, op).await;
    let (both, only_b) = ([a, b], [b]);
    let (r1, r2) = tokio::join!(
        assign(&state, &owner, sid, &both),
        assign(&state, &owner, sid, &only_b),
    );
    let mut statuses = [r1.status, r2.status];
    statuses.sort();
    assert_eq!(statuses, [202, 409], "{} / {}", r1.raw, r2.raw);
    let winner = if r1.status == 202 {
        vec![a, b]
    } else {
        vec![b]
    };
    let mut winner = winner;
    winner.sort();
    assert_eq!(assigned(&state, sid).await, winner);
}

/// Agent hors ligne : 409 avant tout ; file pleine (envoi impossible apres
/// l'enregistrement) : 409 `agent_busy`, action `failed`, association
/// precedente remise.
#[tokio::test]
async fn unsent_order_keeps_the_previous_keys() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let a = added(&state, &owner, &ed25519("a")).await;
    let b = added(&state, &owner, &ed25519("b")).await;

    let r = assign(&state, &owner, sid, &[a]).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "agent_offline");
    assert!(assigned(&state, sid).await.is_empty());

    let mut rx = state.agents.attach_channel(sid);
    let r = assign(&state, &owner, sid, &[a]).await;
    assert_eq!(r.status, 202, "{}", r.raw);
    let op = Uuid::parse_str(r.json()["op_id"].as_str().unwrap()).unwrap();
    received(&state, &mut rx, sid);
    finish(&state, op).await;

    while state
        .agents
        .send(sid, ControlToAgent::RequestMetrics)
        .is_ok()
    {}
    let r = assign(&state, &owner, sid, &[b]).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "agent_busy");
    assert_eq!(assigned(&state, sid).await, vec![a], "association remise");
    let (status, detail): (String, Option<String>) =
        sqlx::query_as("SELECT status, detail FROM server_ops WHERE server_id = $1 AND id <> $2")
            .bind(sid)
            .bind(op)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(status, "failed");
    assert!(detail.unwrap_or_default().contains("Ordre non transmis"));
}

#[tokio::test]
async fn deleting_a_key_lists_the_servers_to_resync() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let admin = login(&state, "admin").await;
    let s1 = node(&state).await;
    let s2 = node(&state).await;
    let s3 = node(&state).await;
    let mut rx1 = state.agents.attach_channel(s1);
    let mut rx2 = state.agents.attach_channel(s2);
    let _rx3 = state.agents.attach_channel(s3);
    let gone = added(&state, &owner, &ed25519("partie")).await;
    let kept = added(&state, &owner, &ed25519("reste")).await;
    for (sid, rx, keys) in [(s1, &mut rx1, vec![gone, kept]), (s2, &mut rx2, vec![gone])] {
        let r = assign(&state, &owner, sid, &keys).await;
        assert_eq!(r.status, 202, "{}", r.raw);
        received(&state, rx, sid);
    }
    let r = assign(&state, &owner, s3, &[kept]).await;
    assert_eq!(r.status, 202, "{}", r.raw);

    // Sans mot de passe : refus, rien n'est supprime.
    let r = send(
        &state,
        &admin,
        "DELETE",
        &format!("/api/ssh-keys/{gone}"),
        Some(json!({ "password": "faux" })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(key_count(&state).await, 2);

    let r = send(
        &state,
        &admin,
        "DELETE",
        &format!("/api/ssh-keys/{gone}"),
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let mut got: Vec<String> = r.json()["resync_server_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    got.sort();
    let mut want = vec![s1.0.to_string(), s2.0.to_string()];
    want.sort();
    assert_eq!(got, want, "serveurs lus avant la cascade");
    assert_eq!(assigned(&state, s1).await, vec![kept]);
    assert!(assigned(&state, s2).await.is_empty());
    assert_eq!(audits(&state, "ssh_key.delete").await, 1);
    assert_eq!(audits(&state, "ssh_key.delete.failure").await, 1);
    // Aucun ordre envoye par la suppression elle-meme.
    assert!(rx1.try_recv().is_err());

    let r = send(
        &state,
        &admin,
        "DELETE",
        &format!("/api/ssh-keys/{gone}"),
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
}

/// Caracteres invisibles hors de la regle commune, dans le commentaire :
/// refuses par le panneau (revue M3).
#[tokio::test]
async fn invisible_characters_in_the_comment_are_refused() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    for c in [
        '\u{061c}',
        '\u{00ad}',
        '\u{180e}',
        '\u{3164}',
        '\u{115f}',
        '\u{e0041}',
    ] {
        let line = ed25519(&format!("admin{c}poste"));
        let r = add(&state, &admin, "poste", &line).await;
        assert_eq!(r.status, 400, "{c:?} : {}", r.raw);
        assert_eq!(r.code(), "invalid_key", "{c:?}");
    }
    assert_eq!(key_count(&state).await, 0);
}

fn ecdsa_p256(comment: &str) -> String {
    let mut point = vec![4u8];
    point.extend_from_slice(&[9u8; 64]);
    let mut blob = Vec::new();
    ssh_string(&mut blob, b"ecdsa-sha2-nistp256");
    ssh_string(&mut blob, b"nistp256");
    ssh_string(&mut blob, &point);
    format!("ecdsa-sha2-nistp256 {} {comment}", STANDARD.encode(blob))
}

/// Cle RSA de `bits` bits (module au bit de poids fort pose).
fn rsa(bits: usize) -> String {
    let mut n = vec![0u8; bits / 8 + 1];
    n[1] = 0x80;
    n[bits / 8] = 1;
    let mut blob = Vec::new();
    ssh_string(&mut blob, b"ssh-rsa");
    ssh_string(&mut blob, &[1, 0, 1]);
    ssh_string(&mut blob, &n);
    format!("ssh-rsa {} rsa", STANDARD.encode(blob))
}

#[tokio::test]
async fn ecdsa_and_rsa_keys_follow_the_common_rule() {
    let (state, _pg) = common::state().await;
    let admin = login(&state, "admin").await;
    let r = add(&state, &admin, "ecdsa", &ecdsa_p256("c")).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.json()["key_type"], "ecdsa-sha2-nistp256");
    let r = add(&state, &admin, "rsa", &rsa(3072)).await;
    assert_eq!(r.status, 201, "{}", r.raw);
    assert_eq!(r.json()["key_type"], "ssh-rsa");
    let r = add(&state, &admin, "rsa faible", &rsa(2048)).await;
    assert_eq!(r.status, 400, "{}", r.raw);
    assert_eq!(r.code(), "invalid_key");
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("3072")
    );
    assert_eq!(key_count(&state).await, 2);
}

/// Serveur local ou revoque, mot de passe faux, identifiant qui n'est pas
/// un UUID : refus, rien d'enregistre ni d'envoye.
#[tokio::test]
async fn assignment_refusals_record_nothing() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let key = added(&state, &owner, &ed25519("c")).await;

    let local = ServerId(Uuid::new_v4());
    sqlx::query(
        "INSERT INTO servers (id, name, kind, cert_fingerprint) VALUES ($1, 'local', 'local', $2)",
    )
    .bind(local)
    .bind(local.0.to_string())
    .execute(&state.db)
    .await
    .unwrap();
    let mut local_rx = state.agents.attach_channel(local);
    let r = assign(&state, &owner, local, &[key]).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "local_server");
    assert!(local_rx.try_recv().is_err());

    let revoked = node(&state).await;
    let mut revoked_rx = state.agents.attach_channel(revoked);
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(revoked)
        .execute(&state.db)
        .await
        .unwrap();
    let r = assign(&state, &owner, revoked, &[key]).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "server_revoked");
    assert!(revoked_rx.try_recv().is_err());

    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);
    let r = send(
        &state,
        &owner,
        "PUT",
        &format!("/api/servers/{}/ssh-keys", sid.0),
        Some(json!({ "key_ids": [key], "password": "pas le bon" })),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert_eq!(audits(&state, "server.ssh_keys.failure").await, 1);

    let r = send(
        &state,
        &owner,
        "PUT",
        &format!("/api/servers/{}/ssh-keys", sid.0),
        Some(json!({ "key_ids": ["pas-un-uuid"], "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    assert_eq!(r.code(), "unknown_key");

    for server in [local, revoked, sid] {
        assert!(assigned(&state, server).await.is_empty());
    }
    assert!(rx.try_recv().is_err());
    let ops: i64 = sqlx::query_scalar("SELECT count(*) FROM server_ops")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(ops, 0);
    assert_eq!(audits(&state, "server.ssh_keys.assign").await, 0);
}

/// Etat du depot de cles d'un serveur, d'apres `GET /api/servers/{id}` :
/// statut de la derniere action `ssh_keys` et marqueur « a resynchroniser ».
async fn sync_state(state: &AppState, s: &Session, server: ServerId) -> (Value, Value) {
    let r = send(state, s, "GET", &format!("/api/servers/{}", server.0), None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let v = r.json();
    (v["ssh_keys_status"].clone(), v["ssh_keys_resync"].clone())
}

fn op_of(r: &Reply) -> Uuid {
    assert_eq!(r.status, 202, "{}", r.raw);
    Uuid::parse_str(r.json()["op_id"].as_str().unwrap()).unwrap()
}

async fn delete_key(state: &AppState, s: &Session, key: Uuid) {
    let r = send(
        state,
        s,
        "DELETE",
        &format!("/api/ssh-keys/{key}"),
        Some(json!({ "password": PASSWORD.as_str() })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
}

/// Revue T14 I1 et I2 : statut du dernier depot rendu par l'API, marqueur
/// « a resynchroniser » garde en base apres une suppression de cle, efface
/// seulement par un depot reussi demande apres cette suppression.
#[tokio::test]
async fn deleting_a_key_marks_servers_until_a_deposit_succeeds() {
    use control_plane::agents::ops;
    use proto::ServerOpOutcome;

    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let untouched = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);
    let k1 = added(&state, &owner, &ed25519("un")).await;
    let k2 = added(&state, &owner, &ed25519("deux")).await;

    // Jamais de depot : aucun statut, rien a resynchroniser.
    assert_eq!(
        sync_state(&state, &owner, untouched).await,
        (Value::Null, json!(false))
    );

    let op1 = op_of(&assign(&state, &owner, sid, &[k1, k2]).await);
    received(&state, &mut rx, sid);
    assert_eq!(
        sync_state(&state, &owner, sid).await,
        (json!("sent"), json!(false))
    );
    ops::record_result(
        &state,
        sid,
        op1,
        ServerOpOutcome::Refused("politique".into()),
    )
    .await
    .unwrap();
    assert_eq!(
        sync_state(&state, &owner, sid).await,
        (json!("refused"), json!(false)),
        "depot refuse : statut rendu, desynchronisation visible"
    );

    // Suppression d'une cle deposee : marqueur pose sur le serveur.
    delete_key(&state, &owner, k1).await;
    assert_eq!(
        sync_state(&state, &owner, sid).await,
        (json!("refused"), json!(true))
    );
    assert_eq!(
        sync_state(&state, &owner, untouched).await,
        (Value::Null, json!(false))
    );

    // Depot qui echoue : le marqueur reste.
    let op2 = op_of(&assign(&state, &owner, sid, &[k2]).await);
    received(&state, &mut rx, sid);
    ops::record_result(&state, sid, op2, ServerOpOutcome::Failed("disque".into()))
        .await
        .unwrap();
    assert_eq!(
        sync_state(&state, &owner, sid).await,
        (json!("failed"), json!(true))
    );

    // Depot sans reponse : le marqueur reste.
    let op3 = op_of(&assign(&state, &owner, sid, &[k2]).await);
    received(&state, &mut rx, sid);
    sqlx::query("UPDATE server_ops SET status = 'no_reply', finished_at = now() WHERE id = $1")
        .bind(op3)
        .execute(&state.db)
        .await
        .unwrap();
    assert_eq!(
        sync_state(&state, &owner, sid).await,
        (json!("no_reply"), json!(true))
    );

    // Depot reussi demande apres la suppression : marqueur efface.
    let op4 = op_of(&assign(&state, &owner, sid, &[k2]).await);
    received(&state, &mut rx, sid);
    ops::record_result(&state, sid, op4, ServerOpOutcome::Done)
        .await
        .unwrap();
    assert_eq!(
        sync_state(&state, &owner, sid).await,
        (json!("done"), json!(false))
    );

    // Cle supprimee pendant un depot qui la contient : le depot reussi ne
    // l'a pas retiree, le marqueur reste.
    let op5 = op_of(&assign(&state, &owner, sid, &[k2]).await);
    received(&state, &mut rx, sid);
    delete_key(&state, &owner, k2).await;
    ops::record_result(&state, sid, op5, ServerOpOutcome::Done)
        .await
        .unwrap();
    assert_eq!(
        sync_state(&state, &owner, sid).await,
        (json!("done"), json!(true))
    );

    // La liste rend les memes champs.
    let r = send(&state, &owner, "GET", "/api/servers", None).await;
    let listed = r
        .json()
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == json!(sid.0.to_string()))
        .cloned()
        .unwrap();
    assert_eq!(listed["ssh_keys_status"], json!("done"));
    assert_eq!(listed["ssh_keys_resync"], json!(true));
}

/// Marqueur « a resynchroniser » d'un serveur, lu en base.
async fn resync_marked(state: &AppState, server: ServerId) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT ssh_keys_resync_at IS NOT NULL FROM servers WHERE id = $1",
    )
    .bind(server.0)
    .fetch_one(&state.db)
    .await
    .unwrap()
}

/// Depose `keys` sur `server` et enregistre un depot reussi.
async fn deposited(state: &AppState, s: &Session, server: ServerId, keys: &[Uuid]) {
    use control_plane::agents::ops;
    let mut rx = state.agents.attach_channel(server);
    let op = op_of(&assign(state, s, server, keys).await);
    received(state, &mut rx, server);
    ops::record_result(state, server, op, proto::ServerOpOutcome::Done)
        .await
        .unwrap();
    assert!(!resync_marked(state, server).await);
}

/// Revue T16 M9 : un serveur revoque n'est pas marque par la suppression
/// d'une cle qu'il portait (aucun depot ne lui sera plus envoye).
#[tokio::test]
async fn deleting_a_key_leaves_revoked_servers_unmarked() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let live = node(&state).await;
    let revoked = node(&state).await;
    let key = added(&state, &owner, &ed25519("secours")).await;
    deposited(&state, &owner, live, &[key]).await;
    deposited(&state, &owner, revoked, &[key]).await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(revoked.0)
        .execute(&state.db)
        .await
        .unwrap();

    delete_key(&state, &owner, key).await;
    assert!(resync_marked(&state, live).await);
    assert!(
        !resync_marked(&state, revoked).await,
        "serveur revoque marque"
    );
}

/// Revue T16 M9 : une seconde suppression de la meme cle repond 404 et ne
/// pose aucun marqueur, y compris quand les deux arrivent ensemble.
#[tokio::test]
async fn deleting_a_key_twice_is_a_404_without_marker() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let key = added(&state, &owner, &ed25519("double")).await;
    deposited(&state, &owner, sid, &[key]).await;

    delete_key(&state, &owner, key).await;
    assert!(resync_marked(&state, sid).await);
    // Marqueur efface a la main : seule la seconde suppression pourrait le reposer.
    sqlx::query("UPDATE servers SET ssh_keys_resync_at = NULL WHERE id = $1")
        .bind(sid.0)
        .execute(&state.db)
        .await
        .unwrap();
    let body = || Some(json!({ "password": PASSWORD.as_str() }));
    let path = format!("/api/ssh-keys/{key}");
    let again = send(&state, &owner, "DELETE", &path, body()).await;
    assert_eq!(again.status, 404, "{}", again.raw);
    assert!(
        !resync_marked(&state, sid).await,
        "404 qui marque le serveur"
    );

    // Deux suppressions simultanees : une seule aboutit.
    let other = added(&state, &owner, &ed25519("simultanee")).await;
    let path = format!("/api/ssh-keys/{other}");
    let (a, b) = tokio::join!(
        send(&state, &owner, "DELETE", &path, body()),
        send(&state, &owner, "DELETE", &path, body())
    );
    let mut statuses = [a.status, b.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 404], "{} / {}", a.raw, b.raw);
    // La cle n'etait deposee nulle part : aucun marqueur.
    assert!(!resync_marked(&state, sid).await);
}
