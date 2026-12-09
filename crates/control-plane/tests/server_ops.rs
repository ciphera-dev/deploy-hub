//! Actions serveur cote panneau (`/api/servers/{id}/ops…`, agents::ops) :
//! ordre signe au moment de l'envoi, une action a la fois par serveur,
//! agents hors ligne ou trop anciens refuses, resultats dedoublonnes et
//! presentes comme rapportes par le serveur, action sans reponse apres
//! `OP_TIMEOUT`, mot de passe root rendu une seule fois au demandeur et
//! jamais en base, renouvellement force du certificat de l'agent.

mod common;

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use common::api::{Reply, Req, call};
use control_plane::agents::certs::{self, Renewals};
use control_plane::agents::ops;
use control_plane::agents::signer;
use control_plane::agents::transport;
use control_plane::auth::password;
use control_plane::state::AppState;
use proto::{AgentToControl, ControlToAgent, ServerOp, ServerOpOutcome};
use serde_json::{Value, json};
use shared::ids::ServerId;
use tokio::sync::mpsc;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Mot de passe des comptes de test, tire a l'execution.
static PASSWORD: LazyLock<String> = LazyLock::new(|| format!("essai-{}", Uuid::new_v4().simple()));

type Session = (String, String);

async fn login(state: &AppState, role: &str) -> Session {
    login_with_id(state, role).await.0
}

/// Session d'un nouveau compte de role `role`, et l'identifiant du compte.
async fn login_with_id(state: &AppState, role: &str) -> (Session, Uuid) {
    let email = format!("{role}-{}@example.com", Uuid::new_v4().simple());
    let user = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) VALUES ($1, $2, $3, $4, 'Test', now())",
    )
    .bind(user)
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
    ((r.token(), r.csrf()), user)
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

/// Demande une action ; rend la reponse.
async fn start(state: &AppState, s: &Session, server: ServerId, body: Value) -> Reply {
    send(
        state,
        s,
        "POST",
        &format!("/api/servers/{}/ops", server.0),
        Some(body),
    )
    .await
}

fn op_body(kind: &str) -> Value {
    json!({ "kind": kind, "password": PASSWORD.as_str() })
}

/// `op_id` d'une reponse 202.
fn op_id(r: &Reply) -> Uuid {
    assert_eq!(r.status, 202, "{}", r.raw);
    Uuid::parse_str(r.json()["op_id"].as_str().expect("op_id")).unwrap()
}

async fn view(state: &AppState, s: &Session, server: ServerId, op: Uuid) -> Value {
    let r = send(
        state,
        s,
        "GET",
        &format!("/api/servers/{}/ops/{op}", server.0),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.cache_control.as_deref(), Some("no-store"));
    r.json()
}

/// Ordre recu par le faux agent : verifie (signature du panneau, serveur
/// vise, echeance de 10 min) et decode.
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
    assert!(
        signed.not_after > now + 9 * 60 && signed.not_after <= now + 10 * 60 + 5,
        "echeance de 10 min"
    );
    let signer = state.ops_signer.as_ref().unwrap();
    let bytes = shared::opsig::verify(&signer.public_key(), server.0, now, &signed)
        .expect("ordre signe par le panneau, pour ce serveur");
    (signed.op_id, proto::decode_server_op(bytes).unwrap())
}

/// Suivi des resultats lance (comme `main`) ; arrete avec la garde.
fn tracker(state: &AppState) -> tokio::sync::watch::Sender<bool> {
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(ops::run(
        state.clone(),
        state.agents.take_op_results(),
        stop_rx,
    ));
    stop_tx
}

/// Attend que l'action quitte `sent`.
async fn settled(state: &AppState, s: &Session, server: ServerId, op: Uuid) -> Value {
    for _ in 0..100 {
        let v = view(state, s, server, op).await;
        if v["status"] != "sent" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("action restee en cours");
}

async fn status_of(state: &AppState, op: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, detail FROM server_ops WHERE id = $1")
        .bind(op)
        .fetch_one(&state.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn reboot_is_sent_and_marked_done() {
    let (state, _pg) = common::state().await;
    let _stop = tracker(&state);
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);

    let r = start(&state, &owner, sid, op_body("reboot")).await;
    let op = op_id(&r);
    let (sent_id, sent_op) = received(&state, &mut rx, sid);
    assert_eq!(sent_id, op, "ordre porte l'op_id de l'action");
    assert_eq!(sent_op, ServerOp::Reboot);
    assert_ne!(op.get_version_num(), 0);
    assert_eq!(op.get_version_num(), 4, "op_id v4 neuf");

    let v = view(&state, &owner, sid, op).await;
    assert_eq!(v["status"], "sent");
    assert_eq!(v["kind"], "reboot");
    assert_eq!(v["reported_by_server"], false);

    state.agents.publish(
        sid,
        AgentToControl::ServerOpResult {
            op_id: op,
            outcome: ServerOpOutcome::Done,
        },
    );
    let v = settled(&state, &owner, sid, op).await;
    assert_eq!(v["status"], "done");
    assert_eq!(
        v["reported_by_server"], true,
        "issue rapportee par le serveur"
    );
    assert!(v["finished_at"].is_string());

    // Audit `server.op.reboot`.
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action = 'server.op.reboot' \
         AND detail->>'op_id' = $1 AND detail->>'server_id' = $2",
    )
    .bind(op.to_string())
    .bind(sid.0.to_string())
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(audited, 1);

    // Historique.
    let r = send(
        &state,
        &owner,
        "GET",
        &format!("/api/servers/{}/ops", sid.0),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let list = r.json();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], op.to_string());
}

#[tokio::test]
async fn op_to_v6_agent_is_refused_as_outdated() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    // v6 : aucune action ; v7 : actions non signees, jamais envoyees.
    for version in [6u16, 7] {
        let sid = node(&state).await;
        let mut rx = state.agents.attach_channel_as(sid, version, None);
        let r = start(&state, &owner, sid, op_body("system_update")).await;
        assert_eq!(r.status, 409, "v{version} : {}", r.raw);
        assert_eq!(r.code(), "agent_outdated");
        assert!(rx.try_recv().is_err(), "rien envoye a l'agent v{version}");
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM server_ops WHERE server_id = $1")
            .bind(sid)
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(n, 0);
    }
    // Hors ligne.
    let offline = node(&state).await;
    let r = start(&state, &owner, offline, op_body("reboot")).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "agent_offline");
}

#[tokio::test]
async fn second_op_is_refused_while_one_runs() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let _rx = state.agents.attach_channel(sid);
    let first = op_id(&start(&state, &owner, sid, op_body("reboot")).await);
    let r = start(&state, &owner, sid, op_body("system_update")).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "op_in_progress");
    // Filet en base : l'index partiel de la migration 0046.
    let dup = sqlx::query(
        "INSERT INTO server_ops (id, server_id, kind, status) VALUES ($1, $2, 'reboot', 'sent')",
    )
    .bind(Uuid::new_v4())
    .bind(sid)
    .execute(&state.db)
    .await;
    assert!(dup.is_err(), "une seule action sent par serveur");
    // Un autre serveur n'est pas bloque.
    let other = node(&state).await;
    let _rx2 = state.agents.attach_channel(other);
    op_id(&start(&state, &owner, other, op_body("reboot")).await);
    assert_eq!(status_of(&state, first).await.0, "sent");
}

#[tokio::test]
async fn stale_op_becomes_no_reply() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let _rx = state.agents.attach_channel(sid);
    let op = op_id(&start(&state, &owner, sid, op_body("reboot")).await);
    assert_eq!(
        ops::expire_stale(&state.db).await.unwrap(),
        0,
        "trop recente"
    );
    sqlx::query("UPDATE server_ops SET created_at = now() - $2::interval WHERE id = $1")
        .bind(op)
        .bind(format!("{} seconds", ops::OP_TIMEOUT.as_secs() + 1))
        .execute(&state.db)
        .await
        .unwrap();
    assert_eq!(ops::expire_stale(&state.db).await.unwrap(), 1);
    let v = view(&state, &owner, sid, op).await;
    assert_eq!(v["status"], "no_reply");
    assert!(v["finished_at"].is_string());
    // Une nouvelle action est de nouveau possible.
    op_id(&start(&state, &owner, sid, op_body("system_update")).await);
    // Un resultat tardif ne change plus l'issue finale.
    ops::record_result(&state, sid, op, ServerOpOutcome::Done)
        .await
        .unwrap();
    assert_eq!(status_of(&state, op).await.0, "no_reply");
}

#[tokio::test]
async fn root_password_is_shown_once_to_the_requester_only() {
    let (state, _pg) = common::state().await;
    let _stop = tracker(&state);
    let owner = login(&state, "owner").await;
    let admin = login(&state, "admin").await;
    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);
    let op = op_id(&start(&state, &owner, sid, op_body("reset_root_password")).await);
    assert_eq!(
        received(&state, &mut rx, sid).1,
        ServerOp::ResetRootPassword
    );

    let secret = format!("racine-{}", Uuid::new_v4().simple());
    let secret = secret.as_str();
    state.agents.publish(
        sid,
        AgentToControl::ServerOpResult {
            op_id: op,
            outcome: ServerOpOutcome::RootPassword(Zeroizing::new(secret.into())),
        },
    );
    // Un autre compte (admin, lecture des serveurs) ne le voit jamais, et
    // sa lecture ne le consomme pas.
    let mut seen_by_admin = settled(&state, &admin, sid, op).await;
    assert_eq!(seen_by_admin["status"], "done");
    assert!(seen_by_admin["root_password"].is_null());
    seen_by_admin = view(&state, &admin, sid, op).await;
    assert!(seen_by_admin["root_password"].is_null());

    assert_eq!(reads(&state, op).await, 0, "rien lu, rien audite");
    let first = view(&state, &owner, sid, op).await;
    assert_eq!(first["root_password"], secret, "rendu au demandeur");
    let again = view(&state, &owner, sid, op).await;
    assert!(again["root_password"].is_null(), "une seule fois");
    assert_eq!(again["status"], "done");
    // Lecture auditee une fois, par le demandeur, sans le secret.
    assert_eq!(reads(&state, op).await, 1);

    // Jamais en base : ni l'action, ni l'audit.
    let leaks: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM server_ops WHERE coalesce(detail, '') LIKE $1) \
              + (SELECT count(*) FROM audit_events WHERE detail::text LIKE $1)",
    )
    .bind(format!("%{secret}%"))
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(leaks, 0);
    // Ni dans l'historique.
    let r = send(
        &state,
        &owner,
        "GET",
        &format!("/api/servers/{}/ops", sid.0),
        None,
    )
    .await;
    assert!(!r.raw.contains(secret));
}

/// Le role est reverifie a la lecture (revue T17, suivi M2 de T13) : un
/// demandeur qui n'est plus proprietaire ne recoit pas le mot de passe, et
/// sa lecture ne le consomme pas.
#[tokio::test]
async fn root_password_needs_the_owner_role_at_reading() {
    let (state, _pg) = common::state().await;
    let _stop = tracker(&state);
    let (owner, owner_id) = login_with_id(&state, "owner").await;
    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);
    let op = op_id(&start(&state, &owner, sid, op_body("reset_root_password")).await);
    received(&state, &mut rx, sid);
    let secret = format!("racine-{}", Uuid::new_v4().simple());
    state.agents.publish(
        sid,
        AgentToControl::ServerOpResult {
            op_id: op,
            outcome: ServerOpOutcome::RootPassword(Zeroizing::new(secret.clone())),
        },
    );
    // Attente par un autre compte : la lecture du demandeur consommerait.
    let admin = login(&state, "admin").await;
    settled(&state, &admin, sid, op).await;
    let set_role = |role: &'static str| {
        let db = state.db.clone();
        async move {
            sqlx::query("UPDATE users SET role = $2 WHERE id = $1")
                .bind(owner_id)
                .bind(role)
                .execute(&db)
                .await
                .unwrap();
        }
    };
    set_role("admin").await;
    let demoted = view(&state, &owner, sid, op).await;
    assert!(demoted["root_password"].is_null(), "role reverifie");
    assert_eq!(reads(&state, op).await, 0, "rien lu, rien audite");
    set_role("owner").await;
    assert_eq!(view(&state, &owner, sid, op).await["root_password"], secret);
    assert_eq!(reads(&state, op).await, 1);
}

/// Lectures auditees du mot de passe root de l'action `op`.
async fn reads(state: &AppState, op: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action = 'server.op.root_password.read' \
         AND detail->>'op_id' = $1",
    )
    .bind(op.to_string())
    .fetch_one(&state.db)
    .await
    .unwrap()
}

/// Action d'un serveur lue par la route d'un autre (IDOR) : 404, et le mot
/// de passe root n'est ni rendu ni consomme.
#[tokio::test]
async fn op_of_another_server_is_not_found() {
    let (state, _pg) = common::state().await;
    let _stop = tracker(&state);
    let owner = login(&state, "owner").await;
    let admin = login(&state, "admin").await;
    let sid = node(&state).await;
    let other = node(&state).await;
    let _rx = state.agents.attach_channel(sid);
    let op = op_id(&start(&state, &owner, sid, op_body("reset_root_password")).await);
    let secret = format!("racine-{}", Uuid::new_v4().simple());
    state.agents.publish(
        sid,
        AgentToControl::ServerOpResult {
            op_id: op,
            outcome: ServerOpOutcome::RootPassword(Zeroizing::new(secret.clone())),
        },
    );
    // Attendu par un autre compte : la lecture ne consomme rien.
    assert_eq!(settled(&state, &admin, sid, op).await["status"], "done");
    for server in [other.0, Uuid::new_v4()] {
        let r = send(
            &state,
            &owner,
            "GET",
            &format!("/api/servers/{server}/ops/{op}"),
            None,
        )
        .await;
        assert_eq!(r.status, 404, "{}", r.raw);
        assert!(!r.raw.contains(&secret));
    }
    assert_eq!(reads(&state, op).await, 0);
    // Toujours la pour le demandeur, par la bonne route.
    assert_eq!(view(&state, &owner, sid, op).await["root_password"], secret);
}

/// Deux demandes simultanees sur le meme serveur : une seule action
/// enregistree et envoyee, l'autre refusee `op_in_progress` (controle
/// prealable ou index 0046 a l'insertion).
#[tokio::test]
async fn concurrent_ops_leave_a_single_one_running() {
    let (state, _pg) = common::state().await;
    let (_owner, owner_id) = login_with_id(&state, "owner").await;
    for _ in 0..10 {
        let sid = node(&state).await;
        let mut rx = state.agents.attach_channel(sid);
        let (a, b) = tokio::join!(
            ops::start(&state, sid, owner_id, ServerOp::Reboot),
            ops::start(&state, sid, owner_id, ServerOp::SystemUpdate),
        );
        let ok = [&a, &b].iter().filter(|r| r.is_ok()).count();
        let busy = [&a, &b]
            .iter()
            .filter(|r| matches!(r, Err(ops::OpError::InProgress)))
            .count();
        assert_eq!((ok, busy), (1, 1), "{a:?} / {b:?}");
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM server_ops WHERE server_id = $1")
            .bind(sid)
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(rows, 1, "une seule ligne");
        received(&state, &mut rx, sid);
        assert!(rx.try_recv().is_err(), "un seul ordre envoye");
    }
}

/// Issues sans rapport avec l'action : mot de passe pour un redemarrage,
/// `Done` sans mot de passe pour une reinitialisation. `failed`, et aucun
/// secret garde.
#[tokio::test]
async fn mismatched_outcomes_fail_without_keeping_a_secret() {
    let (state, _pg) = common::state().await;
    let (owner, owner_id) = login_with_id(&state, "owner").await;
    let sid = node(&state).await;
    let _rx = state.agents.attach_channel(sid);

    let reboot = op_id(&start(&state, &owner, sid, op_body("reboot")).await);
    let secret = format!("racine-{}", Uuid::new_v4().simple());
    assert!(
        ops::record_result(
            &state,
            sid,
            reboot,
            ServerOpOutcome::RootPassword(Zeroizing::new(secret.clone())),
        )
        .await
        .unwrap()
    );
    let (status, detail) = status_of(&state, reboot).await;
    assert_eq!(status, "failed");
    assert!(!detail.unwrap_or_default().contains(&secret));
    assert!(state.root_passwords.take(reboot, owner_id).is_none());
    let v = view(&state, &owner, sid, reboot).await;
    assert!(v["root_password"].is_null());
    assert!(!v.to_string().contains(&secret));

    let reset = op_id(&start(&state, &owner, sid, op_body("reset_root_password")).await);
    ops::record_result(&state, sid, reset, ServerOpOutcome::Done)
        .await
        .unwrap();
    assert_eq!(status_of(&state, reset).await.0, "failed");
    assert!(state.root_passwords.take(reset, owner_id).is_none());
}

/// Ordre non transmis (file de l'agent pleine) : 409 `agent_busy`, action
/// `failed` « Ordre non transmis », aucune ligne `sent` laissee.
#[tokio::test]
async fn unsent_order_ends_failed() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let _rx = state.agents.attach_channel(sid);
    while state
        .agents
        .send(sid, ControlToAgent::RequestMetrics)
        .is_ok()
    {}
    let r = start(&state, &owner, sid, op_body("reboot")).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "agent_busy");
    let rows: Vec<(String, Option<String>, bool)> = sqlx::query_as(
        "SELECT status, detail, reported_by_server FROM server_ops WHERE server_id = $1",
    )
    .bind(sid)
    .fetch_all(&state.db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "failed");
    assert!(
        rows[0]
            .1
            .as_deref()
            .unwrap_or_default()
            .contains("Ordre non transmis")
    );
    assert!(!rows[0].2, "issue posee par le panneau");
}

#[tokio::test]
async fn ops_role_cannot_reset_root_password() {
    let (state, _pg) = common::state().await;
    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);
    for role in ["ops", "admin"] {
        let (s, user) = login_with_id(&state, role).await;
        let r = start(&state, &s, sid, op_body("reset_root_password")).await;
        assert_eq!(r.status, 403, "{role} : {}", r.raw);
        assert_eq!(r.code(), "forbidden");
        // Tentative auditee : compte, serveur, action.
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_events WHERE action = 'server.op.forbidden' \
             AND actor_id = $1 AND detail->>'server_id' = $2 \
             AND detail->>'kind' = 'reset_root_password'",
        )
        .bind(user)
        .bind(sid.0.to_string())
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert_eq!(audited, 1, "{role}");
    }
    assert!(rx.try_recv().is_err());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM server_ops WHERE server_id = $1")
        .bind(sid)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rows, 0);
    // Le role ops peut redemarrer (Servers admin).
    let ops_session = login(&state, "ops").await;
    op_id(&start(&state, &ops_session, sid, op_body("reboot")).await);
    // Le developpeur, non (lecture seule des serveurs).
    let dev = login(&state, "developer").await;
    let r = start(&state, &dev, sid, op_body("reboot")).await;
    assert_eq!(r.status, 403, "{}", r.raw);
}

/// Dossier de configuration avec la CA de l'instance (`ca/ca.crt` et sa
/// cle, comme apres `ciphera init`).
fn config_dir(ca: &pki::Ca) -> common::TempDir {
    let tmp = common::TempDir::new();
    for sub in ["ca", "tls", "agents"] {
        std::fs::create_dir_all(tmp.0.join(sub)).unwrap();
    }
    std::fs::write(tmp.0.join(transport::CA_CRT), ca.cert_pem()).unwrap();
    let key = tmp.0.join(certs::CA_KEY);
    std::fs::write(&key, ca.key_pem().as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    tmp
}

#[tokio::test]
async fn renew_cert_forces_a_signing_request() {
    let (mut state, _pg) = common::state().await;
    let ca = pki::Ca::generate("Ciphera CA").unwrap();
    let dir = config_dir(&ca);
    let data = common::TempDir::new();
    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let cert = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    let leaf = pki::der_from_pem(&cert.cert_pem).unwrap();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, 'noeud-cert', 'remote', 'node', $2)",
    )
    .bind(id)
    .bind(pki::fingerprint_sha256(&leaf))
    .execute(&state.db)
    .await
    .unwrap();
    let renewals = Arc::new(Renewals::new(&dir.0, &data.0));
    state.renewals = Some(renewals.clone());
    let owner = login(&state, "owner").await;

    // Sans certificat connu de la connexion : rien a renouveler.
    let _rx = state.agents.attach_channel(id);
    let r = start(&state, &owner, id, op_body("renew_cert")).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "agent_certificate_unknown");

    let _rx = state
        .agents
        .attach_channel_as(id, proto::PROTO_VERSION, Some(leaf.clone()));
    // Certificat neuf : le renouvellement ordinaire ne le demanderait pas.
    let now = certs::now_unix();
    assert!(pki::renewal_due(&leaf, now) == Some(false));
    let op = op_id(&start(&state, &owner, id, op_body("renew_cert")).await);
    let v = view(&state, &owner, id, op).await;
    assert_eq!(v["status"], "done", "{v}");
    assert_eq!(v["reported_by_server"], false, "issue du panneau");

    // La demande est au signataire : il signe la meme cle, et la reponse
    // est envoyee a l'agent connecte.
    let report = signer::sign_requests(&state.db, &dir.0, &data.0)
        .await
        .unwrap();
    assert_eq!(report.refused, vec![]);
    assert_eq!(report.signed.len(), 1);
    let sent = renewals.agent_responses(now, &[id]);
    assert_eq!(sent.len(), 1);
    let new = pki::der_from_pem(&sent[0].1).unwrap();
    assert_eq!(pki::public_key_der(&new), pki::public_key_der(&leaf));
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE action = 'server.op.renew_cert'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(audited, 1);
}

/// Resultats en double, d'un autre serveur, ou apres une issue finale :
/// ignores. Refus de la politique du noeud : `refused`, message garde.
#[tokio::test]
async fn results_are_deduplicated_and_final_outcomes_kept() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let other = node(&state).await;
    let _rx = state.agents.attach_channel(sid);
    let op = op_id(&start(&state, &owner, sid, op_body("system_update")).await);

    // Un autre serveur ne peut pas conclure l'action de celui-ci.
    ops::record_result(&state, other, op, ServerOpOutcome::Done)
        .await
        .unwrap();
    assert_eq!(status_of(&state, op).await.0, "sent");

    // Texte reel de l'assistant root (`nodeop::authorize`), rendu en
    // `Refused` par le noeud depuis la revue T13.
    let refusal = "system_update : refusé par la politique de ce serveur \
                   (/etc/ciphera-nodeop/policy).";
    ops::record_result(
        &state,
        sid,
        op,
        ServerOpOutcome::Refused(refusal.to_string()),
    )
    .await
    .unwrap();
    // Rejeu apres l'issue finale.
    ops::record_result(&state, sid, op, ServerOpOutcome::Done)
        .await
        .unwrap();
    ops::record_result(
        &state,
        sid,
        op,
        ServerOpOutcome::Failed("Ordre déjà reçu (rejeu)".into()),
    )
    .await
    .unwrap();
    let v = view(&state, &owner, sid, op).await;
    assert_eq!(v["status"], "refused");
    assert_eq!(v["detail"], refusal);
    assert_eq!(v["reported_by_server"], true);
}

/// `AgentUpdate` en echec apres 30 min alors que l'updater a fini : la
/// version rapportee par l'agent a sa reconnexion conclut l'action.
#[tokio::test]
async fn agent_update_is_reconciled_with_the_reported_version() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);

    // Version malformee : refusee avant tout envoi.
    let r = start(
        &state,
        &owner,
        sid,
        json!({ "kind": "agent_update", "version": "0.3.0; reboot", "password": PASSWORD.as_str() }),
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.raw);
    let r = start(&state, &owner, sid, op_body("agent_update")).await;
    assert_eq!(r.status, 422, "version requise : {}", r.raw);

    let op = op_id(
        &start(
            &state,
            &owner,
            sid,
            json!({ "kind": "agent_update", "version": "v0.3.0", "password": PASSWORD.as_str() }),
        )
        .await,
    );
    assert_eq!(
        received(&state, &mut rx, sid).1,
        ServerOp::AgentUpdate {
            version: "v0.3.0".into()
        }
    );
    ops::record_result(
        &state,
        sid,
        op,
        ServerOpOutcome::Failed("Délai dépassé".into()),
    )
    .await
    .unwrap();
    assert_eq!(status_of(&state, op).await.0, "failed");
    // Autre version : rien.
    assert!(
        !ops::reconcile_agent_update(&state.db, sid, "0.2.9")
            .await
            .unwrap()
    );
    assert_eq!(status_of(&state, op).await.0, "failed");
    // Version demandee rapportee a la reconnexion : terminee.
    assert!(
        ops::reconcile_agent_update(&state.db, sid, "0.3.0")
            .await
            .unwrap()
    );
    let v = view(&state, &owner, sid, op).await;
    assert_eq!(v["status"], "done");
    assert_eq!(v["version"], "v0.3.0");

    // Ordre jamais transmis (file pleine) : l'agent revenu dans cette
    // version ne conclut pas l'action `done`.
    let mut full = 0;
    while state
        .agents
        .send(sid, ControlToAgent::RequestMetrics)
        .is_ok()
    {
        full += 1;
    }
    assert!(full > 0);
    let body =
        json!({ "kind": "agent_update", "version": "v0.4.0", "password": PASSWORD.as_str() });
    let r = start(&state, &owner, sid, body).await;
    assert_eq!(r.code(), "agent_busy", "{}", r.raw);
    let unsent: Uuid =
        sqlx::query_scalar("SELECT id FROM server_ops WHERE server_id = $1 AND version = 'v0.4.0'")
            .bind(sid)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(status_of(&state, unsent).await.0, "failed");
    assert!(
        !ops::reconcile_agent_update(&state.db, sid, "0.4.0")
            .await
            .unwrap()
    );
    assert_eq!(status_of(&state, unsent).await.0, "failed");

    // Version deja rapportee par l'agent : refusee a la demande (409,
    // avant le step-up), rien d'enregistre.
    while rx.try_recv().is_ok() {}
    sqlx::query("UPDATE servers SET agent_version = '0.4.0' WHERE id = $1")
        .bind(sid)
        .execute(&state.db)
        .await
        .unwrap();
    let body = json!({ "kind": "agent_update", "version": "v0.4.0", "password": "faux" });
    let r = start(&state, &owner, sid, body).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "already_on_version");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM server_ops WHERE server_id = $1")
        .bind(sid)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(n, 2);
    assert!(rx.try_recv().is_err());
    // Une autre version reste possible.
    let body =
        json!({ "kind": "agent_update", "version": "v0.5.0", "password": PASSWORD.as_str() });
    op_id(&start(&state, &owner, sid, body).await);
}

/// Sans cle de signature : aucune action envoyee (409 explicite) ; serveur
/// local : pas d'assistant root ; serveur revoque : refuse.
#[tokio::test]
async fn unsigned_local_and_revoked_are_refused() {
    let (mut state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let sid = node(&state).await;
    let mut rx = state.agents.attach_channel(sid);
    let signer = state.ops_signer.take();
    let r = start(&state, &owner, sid, op_body("reboot")).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "ops_signer_unavailable");
    assert!(rx.try_recv().is_err());
    state.ops_signer = signer;

    let local = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, cert_fingerprint) VALUES ($1, 'local', 'local', $2)",
    )
    .bind(local)
    .bind(local.to_string())
    .execute(&state.db)
    .await
    .unwrap();
    let _local_rx = state.agents.attach_channel(ServerId(local));
    let r = start(&state, &owner, ServerId(local), op_body("reboot")).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "local_server");

    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(sid)
        .execute(&state.db)
        .await
        .unwrap();
    let r = start(&state, &owner, sid, op_body("reboot")).await;
    assert_eq!(r.status, 409, "{}", r.raw);
    assert_eq!(r.code(), "server_revoked");

    // Mauvais mot de passe : rien d'envoye ni d'enregistre.
    let ok = node(&state).await;
    let mut ok_rx = state.agents.attach_channel(ok);
    let r = start(
        &state,
        &owner,
        ok,
        json!({ "kind": "reboot", "password": "pas le bon" }),
    )
    .await;
    assert_eq!(r.status, 401, "{}", r.raw);
    assert!(ok_rx.try_recv().is_err());
    // Cles SSH : par leur propre route.
    let r = start(&state, &owner, ok, op_body("ssh_keys")).await;
    assert_eq!(r.status, 422, "{}", r.raw);
}
