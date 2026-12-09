//! Lien QUIC + mTLS plan de controle <-> agent : certificat client
//! obligatoire et emis par la CA de l'instance, agent enregistre et non
//! revoque, version du `Hello` negociee, `State` renvoye a chaque
//! reconnexion.
//! PostgreSQL requis (voir `common::database`) ; QUIC en UDP local.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ciphera_agent::config::{AgentConfig, Identity};
use ciphera_agent::transport::{Agent, client_config, fixed_state};
use control_plane::agents::certs::Renewals;
use control_plane::agents::registry::{AgentRegistry, SendError};
use control_plane::agents::{servers, signer, transport};
use control_plane::cli::admin;
use pki::Ca;
use proto::{
    ALPN, AgentState, AgentToControl, ControlToAgent, DeploymentOutcome, ImageRef,
    MIN_PROTO_VERSION, NodeInfo, NodeMetrics, NodeRole, PROTO_VERSION, RunningDeployment, ServerOp,
    ServerOpOutcome, Stage, StageStatus, codec, error_code,
};
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{ConnectionError, Endpoint};
use shared::ids::{DeploymentId, ServerId, ServiceId};
use sqlx::PgPool;
use tokio::sync::{broadcast, mpsc, watch};

const WAIT: Duration = Duration::from_secs(10);

struct Link {
    addr: SocketAddr,
    registry: AgentRegistry,
    endpoint: Endpoint,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.endpoint.close(0u32.into(), b"fin du test");
    }
}

/// Lien du plan de controle sur 127.0.0.1 (port ephemere), certificat
/// serveur `localhost` emis par `ca`.
fn start(db: &PgPool, ca: &Ca) -> Link {
    let mut server = ca.issue_server_cert(&["localhost".into()]).unwrap();
    let tls = transport::LinkTls {
        ca_cert_pem: ca.cert_pem().to_string(),
        cert_pem: server.cert_pem.clone(),
        key_pem: server.key_pem.take().unwrap(),
    };
    let endpoint = transport::bind(
        "127.0.0.1:0".parse().unwrap(),
        transport::server_config(&tls).unwrap(),
    )
    .unwrap();
    let registry = AgentRegistry::new();
    tokio::spawn(transport::serve(
        endpoint.clone(),
        registry.clone(),
        db.clone(),
    ));
    Link {
        addr: endpoint.local_addr().unwrap(),
        registry,
        endpoint,
    }
}

/// Identite d'agent : cle generee cote agent, certificat signe par `issuer`,
/// confiance dans `trusted` (CA du plan de controle). Renvoie aussi le
/// certificat PEM (pour l'enregistrer en base).
fn identity(issuer: &Ca, trusted: &Ca, id: ServerId) -> (Identity, String) {
    let key = pki::AgentKey::generate().unwrap();
    let cert = issuer.issue_agent_cert(id, key.public_key_der()).unwrap();
    let identity = Identity::from_pem(
        cert.cert_pem.as_bytes(),
        key.key_pem().as_bytes(),
        trusted.cert_pem().as_bytes(),
    )
    .unwrap();
    (identity, cert.cert_pem)
}

fn agent_config(addr: SocketAddr) -> AgentConfig {
    AgentConfig {
        dir: std::env::temp_dir(),
        control_addr: addr,
        server_name: "localhost".into(),
        state_db: std::env::temp_dir().join("unused-state.db"),
        proxy_socket: std::env::temp_dir().join("unused-proxy.sock"),
        panel_upstream: SocketAddr::from(([127, 0, 0, 1], 8444)),
        role: proto::NodeRole::Control,
    }
}

/// Connexion brute + `Hello` ; renvoie la premiere reponse, ou la cause de
/// la fermeture de la connexion.
async fn hello(
    client: quinn::ClientConfig,
    addr: SocketAddr,
    hello: AgentToControl,
) -> Result<(quinn::Connection, Option<ControlToAgent>), ConnectionError> {
    let endpoint = ciphera_agent::transport::client_endpoint(addr).unwrap();
    let connecting = endpoint.connect_with(client, addr, "localhost").unwrap();
    let conn = tokio::time::timeout(WAIT, connecting)
        .await
        .expect("delai de connexion depasse")?;
    let attempt = async {
        let (mut send, mut recv) = conn.open_bi().await.ok()?;
        codec::write_frame(&mut send, &hello).await.ok()?;
        codec::read_frame::<_, ControlToAgent>(&mut recv).await.ok()
    };
    match tokio::time::timeout(WAIT, attempt)
        .await
        .expect("delai depasse")
    {
        Some(reply) => Ok((conn, reply)),
        None => Err(tokio::time::timeout(WAIT, conn.closed())
            .await
            .expect("fermeture attendue")),
    }
}

/// Refus a la poignee de main TLS (alerte TLS = erreur QUIC « crypto »
/// 0x100-0x1ff), et non une fermeture applicative du plan de controle.
fn assert_tls_rejected(
    result: Result<(quinn::Connection, Option<ControlToAgent>), ConnectionError>,
) {
    let code = match result {
        Err(ConnectionError::ConnectionClosed(close)) => u64::from(close.error_code),
        Err(ConnectionError::TransportError(e)) => u64::from(e.code),
        Err(other) => panic!("refus TLS attendu, obtenu : {other:?}"),
        Ok((_, reply)) => panic!("connexion acceptee (reponse : {reply:?})"),
    };
    assert!(
        (0x100..0x200).contains(&code),
        "code {code:#x} : pas une alerte TLS"
    );
}

/// Fermeture applicative par le plan de controle avec ce code.
fn assert_app_closed(
    result: Result<(quinn::Connection, Option<ControlToAgent>), ConnectionError>,
    code: u32,
) {
    match result {
        Err(ConnectionError::ApplicationClosed(close)) => {
            assert_eq!(close.error_code, quinn::VarInt::from_u32(code), "{close:?}")
        }
        Err(other) => panic!("fermeture applicative {code} attendue, obtenu : {other:?}"),
        Ok((_, reply)) => panic!("connexion acceptee (reponse : {reply:?})"),
    }
}

/// Client brut qui fait confiance a `ca`, avec ou sans certificat client.
fn raw_client(ca: &Ca, client_cert: Option<(&str, &str)>) -> quinn::ClientConfig {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(ca.cert_pem().as_bytes()).unwrap())
        .unwrap();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(shared::tls::provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots);
    let mut tls = match client_cert {
        None => builder.with_no_client_auth(),
        Some((cert, key)) => builder
            .with_client_auth_cert(
                vec![CertificateDer::from_pem_slice(cert.as_bytes()).unwrap()],
                PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
            )
            .unwrap(),
    };
    tls.alpn_protocols = vec![ALPN.to_vec()];
    quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()))
}

async fn next_state(
    events: &mut broadcast::Receiver<(ServerId, AgentToControl)>,
    id: ServerId,
) -> AgentState {
    tokio::time::timeout(WAIT, async {
        loop {
            match events.recv().await.unwrap() {
                (from, AgentToControl::State(state)) if from == id => return state,
                _ => {}
            }
        }
    })
    .await
    .expect("State attendu")
}

fn running() -> AgentState {
    AgentState {
        deployments: vec![RunningDeployment {
            deployment_id: DeploymentId::new(),
            service_id: ServiceId::new(),
            image: ImageRef("ghcr.io/acme/web:1".into()),
            healthy: true,
            serving: true,
            runs_as_root: false,
        }],
        in_progress: vec![DeploymentId::new()],
        outcomes: vec![DeploymentOutcome {
            deployment_id: DeploymentId::new(),
            stage: Stage::Switch,
            status: StageStatus::Succeeded,
        }],
    }
}

fn hello_of(id: ServerId) -> AgentToControl {
    AgentToControl::Hello {
        version: PROTO_VERSION,
        agent_id: id,
    }
}

#[tokio::test]
async fn agent_without_client_cert_rejected() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (_, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    // Client qui fait confiance a la CA mais ne presente aucun certificat.
    let result = hello(raw_client(&ca, None), link.addr, hello_of(id)).await;
    assert_tls_rejected(result);
    assert!(!link.registry.is_connected(id));
}

#[tokio::test]
async fn agent_with_cert_from_other_ca_rejected() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let other = Ca::generate("autre").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    // Meme enregistre en base (empreinte exacte), un certificat d'une autre
    // CA ne passe pas la verification de chaine.
    let (identity, cert_pem) = identity(&other, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let result = hello(client_config(&identity).unwrap(), link.addr, hello_of(id)).await;
    assert_tls_rejected(result);
    assert!(!link.registry.is_connected(id));
}

#[tokio::test]
async fn server_cert_of_the_instance_ca_rejected_as_client_cert() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    // Certificat serveur (EKU ServerAuth, pas de SAN d'agent) de la bonne CA.
    let mut server = ca.issue_server_cert(&["agent.example".into()]).unwrap();
    let key = server.key_pem.take().unwrap();
    let client = raw_client(&ca, Some((&server.cert_pem, &key)));
    let result = hello(client, link.addr, hello_of(ServerId::new())).await;
    assert_tls_rejected(result);
}

#[tokio::test]
async fn agent_with_unknown_or_revoked_cert_rejected() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    let client = client_config(&identity).unwrap();

    // Bonne CA mais aucune ligne `servers` : refuse avec UNAUTHORIZED.
    let unknown = hello(client.clone(), link.addr, hello_of(id)).await;
    assert_app_closed(unknown, error_code::UNAUTHORIZED);

    // Enregistre puis revoque : refuse.
    servers::register_local(&db, &cert_pem).await.unwrap();
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    let revoked = hello(client.clone(), link.addr, hello_of(id)).await;
    assert_app_closed(revoked, error_code::UNAUTHORIZED);

    // Non revoque : accepte, Hello de meme version en reponse.
    sqlx::query("UPDATE servers SET revoked_at = NULL WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    let (_conn, reply) = hello(client, link.addr, hello_of(id)).await.unwrap();
    assert_eq!(
        reply,
        Some(ControlToAgent::Hello {
            version: PROTO_VERSION
        })
    );
}

#[tokio::test]
async fn hello_with_another_agent_id_rejected() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();
    let result = hello(
        client_config(&identity).unwrap(),
        link.addr,
        hello_of(ServerId::new()),
    )
    .await;
    assert_app_closed(result, error_code::UNAUTHORIZED);
    assert!(!link.registry.is_connected(id));
}

#[tokio::test]
async fn extra_streams_get_no_credit() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();
    let endpoint = ciphera_agent::transport::client_endpoint(link.addr).unwrap();
    let conn = endpoint
        .connect_with(client_config(&identity).unwrap(), link.addr, "localhost")
        .unwrap()
        .await
        .unwrap();
    // Flux du protocole garde ouvert pendant tout le test.
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    codec::write_frame(&mut send, &hello_of(id)).await.unwrap();
    let reply = codec::read_frame::<_, ControlToAgent>(&mut recv)
        .await
        .unwrap();
    assert!(matches!(reply, Some(ControlToAgent::Hello { .. })));

    // Un seul flux bidirectionnel, aucun unidirectionnel : pas de credit.
    let short = Duration::from_millis(500);
    let uni = tokio::time::timeout(short, conn.open_uni()).await;
    assert!(
        uni.is_err(),
        "flux unidirectionnel accorde : {:?}",
        uni.map(|r| r.map(|_| ()))
    );
    assert!(
        tokio::time::timeout(short, conn.open_bi()).await.is_err(),
        "second flux bidirectionnel accorde"
    );
    assert!(link.registry.is_connected(id));
    assert!(conn.close_reason().is_none());
    drop((send, recv));
}

#[tokio::test]
async fn agent_v5_is_refused_with_version_mismatch() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();
    // Sous la version minimale acceptee (6).
    let old = MIN_PROTO_VERSION - 1;
    assert_eq!(old, 5);

    let endpoint = ciphera_agent::transport::client_endpoint(link.addr).unwrap();
    let conn = endpoint
        .connect_with(client_config(&identity).unwrap(), link.addr, "localhost")
        .unwrap()
        .await
        .unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    codec::write_frame(
        &mut send,
        &AgentToControl::Hello {
            version: old,
            agent_id: id,
        },
    )
    .await
    .unwrap();
    let reply = tokio::time::timeout(WAIT, codec::read_frame::<_, ControlToAgent>(&mut recv))
        .await
        .unwrap();
    assert!(!matches!(reply, Ok(Some(ControlToAgent::Hello { .. }))));
    match tokio::time::timeout(WAIT, conn.closed()).await.unwrap() {
        ConnectionError::ApplicationClosed(close) => {
            assert_eq!(
                close.error_code,
                quinn::VarInt::from_u32(error_code::VERSION_MISMATCH)
            );
            let reason = String::from_utf8_lossy(&close.reason);
            assert!(reason.contains("version"), "raison : {reason}");
        }
        other => panic!("fermeture inattendue : {other:?}"),
    }
    // Refus note comme etat du serveur (Vue d'ensemble), efface par une
    // connexion reussie.
    let status = link.registry.link_error(id).expect("etat du serveur");
    assert!(
        status.contains(&format!("agent en version {old}"))
            && status.contains(&format!("plan de contrôle en version {PROTO_VERSION}")),
        "{status}"
    );
    assert!(!link.registry.is_connected(id));
    assert_eq!(link.registry.version(id), None);

    let (_conn, reply) = hello(
        client_config(&identity).unwrap(),
        link.addr,
        AgentToControl::Hello {
            version: PROTO_VERSION,
            agent_id: id,
        },
    )
    .await
    .unwrap();
    assert!(matches!(reply, Some(ControlToAgent::Hello { .. })));
    wait_until("connexion", || link.registry.is_connected(id)).await;
    assert_eq!(link.registry.link_error(id), None);
    assert_eq!(link.registry.version(id), Some(PROTO_VERSION));
}

/// Agent connecte en version `version` (connexion gardee ouverte par le
/// flux renvoye) ; renvoie aussi le `Hello` du plan de controle.
async fn connect_as(
    link: &Link,
    identity: &Identity,
    id: ServerId,
    version: u16,
) -> (
    quinn::Connection,
    quinn::SendStream,
    quinn::RecvStream,
    Option<ControlToAgent>,
) {
    let endpoint = ciphera_agent::transport::client_endpoint(link.addr).unwrap();
    let conn = endpoint
        .connect_with(client_config(identity).unwrap(), link.addr, "localhost")
        .unwrap()
        .await
        .unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    codec::write_frame(
        &mut send,
        &AgentToControl::Hello {
            version,
            agent_id: id,
        },
    )
    .await
    .unwrap();
    let reply = tokio::time::timeout(WAIT, codec::read_frame::<_, ControlToAgent>(&mut recv))
        .await
        .unwrap()
        .unwrap();
    (conn, send, recv, reply)
}

#[tokio::test]
async fn agent_v6_is_accepted_and_negotiates_6() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, _send, _recv, reply) = connect_as(&link, &identity, id, 6).await;
    assert_eq!(reply, Some(ControlToAgent::Hello { version: 6 }));
    wait_until("connexion", || link.registry.is_connected(id)).await;
    assert_eq!(link.registry.version(id), Some(6));
    assert_eq!(link.registry.link_error(id), None);
    assert!(conn.close_reason().is_none());
}

#[tokio::test]
async fn agent_newer_than_the_control_plane_speaks_its_version() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (_conn, _send, _recv, reply) = connect_as(&link, &identity, id, PROTO_VERSION + 1).await;
    assert_eq!(
        reply,
        Some(ControlToAgent::Hello {
            version: PROTO_VERSION
        })
    );
    wait_until("connexion", || link.registry.is_connected(id)).await;
    assert_eq!(link.registry.version(id), Some(PROTO_VERSION));
}

#[tokio::test]
async fn server_op_is_not_sent_to_a_v6_agent() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (_conn, _send, mut recv, _) = connect_as(&link, &identity, id, 6).await;
    wait_until("connexion", || link.registry.is_connected(id)).await;
    let op = ControlToAgent::ServerOp {
        op_id: uuid::Uuid::new_v4(),
        op: ServerOp::Reboot,
    };
    assert_eq!(link.registry.send(id, op), Err(SendError::Unsupported));
    // Un ordre de la v6 passe toujours, et c'est lui qui arrive : rien de
    // la v7 n'a ete ecrit sur le lien.
    assert_eq!(
        link.registry.send(id, ControlToAgent::RequestMetrics),
        Ok(())
    );
    assert_eq!(
        next_order(&mut recv).await,
        Some(ControlToAgent::RequestMetrics)
    );
}

/// Ordre suivant recu par l'agent, hors CA de confiance (envoyees a la
/// connexion quand un signataire est configure).
async fn next_order(recv: &mut quinn::RecvStream) -> Option<ControlToAgent> {
    tokio::time::timeout(WAIT, async {
        loop {
            match codec::read_frame::<_, ControlToAgent>(recv).await {
                Ok(Some(ControlToAgent::TrustedCas { .. })) => continue,
                other => return other,
            }
        }
    })
    .await
    .unwrap()
    .unwrap()
}

#[tokio::test]
async fn server_op_is_sent_to_a_v7_agent() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (_conn, _send, mut recv, _) = connect_as(&link, &identity, id, 7).await;
    wait_until("connexion", || link.registry.is_connected(id)).await;
    let op = ControlToAgent::ServerOp {
        op_id: uuid::Uuid::new_v4(),
        op: ServerOp::Reboot,
    };
    assert_eq!(link.registry.send(id, op.clone()), Ok(()));
    assert_eq!(next_order(&mut recv).await, Some(op));
}

/// Ordre signe par le plan de controle (revue T12, I2) pour l'agent `id`
/// qui annonce `version` ; rend ce que l'agent a recu (s'il l'a recu).
async fn send_signed_order(
    version: u16,
) -> (
    Result<(), SendError>,
    Option<ControlToAgent>,
    ControlToAgent,
) {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();
    let (_conn, _send, mut recv, _) = connect_as(&link, &identity, id, version).await;
    wait_until("connexion", || link.registry.is_connected(id)).await;
    let signer = control_plane::agents::opsign::OpSigner::generate();
    let order = signer
        .order(id.0, uuid::Uuid::new_v4(), &ServerOp::Reboot, 1_800_000_000)
        .unwrap();
    let sent = link.registry.send(id, order.clone());
    // Marqueur v6 derriere : seul lui arrive si l'ordre n'est pas parti.
    link.registry
        .send(id, ControlToAgent::RequestMetrics)
        .unwrap();
    let first = next_order(&mut recv).await;
    (sent, first, order)
}

#[tokio::test]
async fn signed_server_op_is_not_sent_to_a_v7_agent() {
    let (sent, first, _) = send_signed_order(7).await;
    assert_eq!(sent, Err(SendError::Unsupported));
    assert_eq!(first, Some(ControlToAgent::RequestMetrics));
}

#[tokio::test]
async fn signed_server_op_reaches_a_v8_agent_unchanged() {
    let (sent, first, order) = send_signed_order(8).await;
    assert_eq!(sent, Ok(()));
    assert_eq!(first, Some(order));
}

fn sample_node_info() -> NodeInfo {
    NodeInfo {
        agent_version: "0.2.0".into(),
        role: NodeRole::Node,
        hostname: "srv-1".into(),
        os: "Debian GNU/Linux 13 (trixie)".into(),
        kernel: "6.12.48+deb13-amd64".into(),
        arch: "x86_64".into(),
    }
}

/// Colonnes de `servers` remplies par le lien.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct LinkColumns {
    address: Option<String>,
    proto_version: Option<i32>,
    hostname: Option<String>,
    os: Option<String>,
    kernel: Option<String>,
    arch: Option<String>,
    agent_version: Option<String>,
    role: String,
    /// `last_seen_at` en secondes Unix.
    last_seen: Option<f64>,
}

async fn link_columns(db: &PgPool, id: ServerId) -> LinkColumns {
    sqlx::query_as(
        "SELECT address, proto_version, hostname, os, kernel, arch, agent_version, role, \
         extract(epoch FROM last_seen_at)::float8 AS last_seen FROM servers WHERE id = $1",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap()
}

/// Attend que la connexion soit notee en base (`proto_version` rempli).
async fn wait_recorded(db: &PgPool, id: ServerId) -> LinkColumns {
    let db = db.clone();
    wait_for_async("connexion notee en base", || {
        let db = db.clone();
        async move { link_columns(&db, id).await.proto_version.is_some() }
    })
    .await;
    link_columns(&db, id).await
}

async fn assert_closed_with(conn: &quinn::Connection, code: u32) {
    match tokio::time::timeout(WAIT, conn.closed()).await.unwrap() {
        ConnectionError::ApplicationClosed(close) => {
            assert_eq!(close.error_code, quinn::VarInt::from_u32(code), "{close:?}")
        }
        other => panic!("fermeture inattendue : {other:?}"),
    }
}

#[tokio::test]
async fn node_info_is_stored_after_hello() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, mut send, _recv, _) = connect_as(&link, &identity, id, 7).await;
    let mut events = link.registry.subscribe();
    codec::write_frame(&mut send, &AgentToControl::NodeInfo(sample_node_info()))
        .await
        .unwrap();
    let dbc = db.clone();
    wait_for_async("NodeInfo enregistre", || {
        let db = dbc.clone();
        async move { link_columns(&db, id).await.hostname.is_some() }
    })
    .await;
    let row = link_columns(&db, id).await;
    assert_eq!(row.address.as_deref(), Some("127.0.0.1"));
    assert_eq!(row.proto_version, Some(7));
    assert_eq!(row.hostname.as_deref(), Some("srv-1"));
    assert_eq!(row.os.as_deref(), Some("Debian GNU/Linux 13 (trixie)"));
    assert_eq!(row.kernel.as_deref(), Some("6.12.48+deb13-amd64"));
    assert_eq!(row.arch.as_deref(), Some("x86_64"));
    assert_eq!(row.agent_version.as_deref(), Some("0.2.0"));
    assert!(row.last_seen.is_some());
    // Le role vient de l'enrolement, jamais de la declaration de l'agent.
    assert_eq!(row.role, "control");
    // Enregistre, pas diffuse aux abonnes du registre.
    assert!(events.try_recv().is_err());
    assert!(conn.close_reason().is_none());
}

#[tokio::test]
async fn agent_sends_node_info_once_connected_in_v7() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let mut agent =
        Agent::new(&agent_config(link.addr), &identity, fixed_state(running())).unwrap();
    agent.retry = Duration::from_millis(50);
    let mut events = link.registry.subscribe();
    let (inbox_tx, _inbox) = mpsc::channel(8);
    let (_outbox_tx, outbox) = mpsc::channel(8);
    let runner = tokio::spawn(async move { agent.run(inbox_tx, outbox).await });
    // `State` suit `NodeInfo` sur le meme flux : NodeInfo est deja traite.
    next_state(&mut events, id).await;
    let dbc = db.clone();
    wait_for_async("NodeInfo de l'agent", || {
        let db = dbc.clone();
        async move { link_columns(&db, id).await.arch.is_some() }
    })
    .await;
    let row = link_columns(&db, id).await;
    assert_eq!(row.arch.as_deref(), Some(std::env::consts::ARCH));
    assert!(row.agent_version.is_some());
    assert_eq!(row.proto_version, Some(i32::from(PROTO_VERSION)));
    // Une seule connexion : un `NodeInfo` en double ou hors limites fermerait
    // le lien en PROTOCOL, l'agent se reconnecterait (50 ms) et renverrait
    // `State`, et `last_seen_at` avancerait.
    let quiet = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            match events.recv().await {
                Ok((from, AgentToControl::State(_))) if from == id => return,
                Ok(_) => {}
                Err(_) => std::future::pending::<()>().await,
            }
        }
    })
    .await;
    assert!(
        quiet.is_err(),
        "reconnexion de l'agent : State recu deux fois"
    );
    assert_eq!(link_columns(&db, id).await.last_seen, row.last_seen);
    assert!(link.registry.is_connected(id));
    runner.abort();
}

#[tokio::test]
async fn oversized_node_info_closes_the_link_with_protocol() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, mut send, _recv, _) = connect_as(&link, &identity, id, 7).await;
    wait_until("connexion", || link.registry.is_connected(id)).await;
    wait_recorded(&db, id).await;
    let mut events = link.registry.subscribe();
    let info = NodeInfo {
        hostname: "h".repeat(300),
        ..sample_node_info()
    };
    const _: () = assert!(300 > proto::MAX_NODE_INFO_FIELD);
    codec::write_frame(&mut send, &AgentToControl::NodeInfo(info))
        .await
        .unwrap();
    assert_closed_with(&conn, error_code::PROTOCOL).await;
    // Rien n'a ete diffuse aux abonnes, rien d'ecrit.
    assert!(events.try_recv().is_err());
    let row = link_columns(&db, id).await;
    assert_eq!(
        (
            row.hostname,
            row.os,
            row.kernel,
            row.arch,
            row.agent_version
        ),
        (None, None, None, None, None)
    );
}

#[tokio::test]
async fn v6_agent_is_recorded_without_node_info() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, _send, _recv, _) = connect_as(&link, &identity, id, 6).await;
    let row = wait_recorded(&db, id).await;
    assert_eq!(row.address.as_deref(), Some("127.0.0.1"));
    assert_eq!(row.proto_version, Some(6));
    assert!(row.last_seen.is_some());
    assert_eq!(
        (
            row.hostname,
            row.os,
            row.kernel,
            row.arch,
            row.agent_version
        ),
        (None, None, None, None, None)
    );
    assert!(conn.close_reason().is_none());
}

#[tokio::test]
async fn node_info_from_a_v6_agent_closes_the_link_with_protocol() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, mut send, _recv, _) = connect_as(&link, &identity, id, 6).await;
    wait_recorded(&db, id).await;
    codec::write_frame(&mut send, &AgentToControl::NodeInfo(sample_node_info()))
        .await
        .unwrap();
    assert_closed_with(&conn, error_code::PROTOCOL).await;
    assert_eq!(link_columns(&db, id).await.hostname, None);
}

#[tokio::test]
async fn second_node_info_closes_the_link_with_protocol() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, mut send, _recv, _) = connect_as(&link, &identity, id, 7).await;
    codec::write_frame(&mut send, &AgentToControl::NodeInfo(sample_node_info()))
        .await
        .unwrap();
    let second = NodeInfo {
        hostname: "autre".into(),
        ..sample_node_info()
    };
    codec::write_frame(&mut send, &AgentToControl::NodeInfo(second))
        .await
        .unwrap();
    assert_closed_with(&conn, error_code::PROTOCOL).await;
    // Le premier est garde, le second ignore.
    assert_eq!(
        link_columns(&db, id).await.hostname.as_deref(),
        Some("srv-1")
    );
}

#[tokio::test]
async fn last_seen_advances_at_disconnection() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, _send, _recv, _) = connect_as(&link, &identity, id, 7).await;
    wait_until("connexion", || link.registry.is_connected(id)).await;
    let connected_at = wait_recorded(&db, id).await.last_seen.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    conn.close(0u32.into(), b"fin");
    let dbc = db.clone();
    wait_for_async("last_seen_at a la deconnexion", || {
        let db = dbc.clone();
        async move { link_columns(&db, id).await.last_seen.unwrap() > connected_at }
    })
    .await;
    wait_until("deconnexion", || !link.registry.is_connected(id)).await;
}

#[tokio::test]
async fn mapped_ipv6_address_is_stored_canonical() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let id = ServerId::new();
    let (_, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    // Lien ecoute sur `::` : un client IPv4 arrive en `::ffff:a.b.c.d`.
    let mapped: std::net::IpAddr = "::ffff:127.0.0.1".parse().unwrap();
    servers::record_connection(&db, id, mapped, 7)
        .await
        .unwrap();
    assert_eq!(
        link_columns(&db, id).await.address.as_deref(),
        Some("127.0.0.1")
    );
    let v6: std::net::IpAddr = "2001:db8::1".parse().unwrap();
    servers::record_connection(&db, id, v6, 6).await.unwrap();
    let row = link_columns(&db, id).await;
    assert_eq!(row.address.as_deref(), Some("2001:db8::1"));
    assert_eq!(row.proto_version, Some(6));
}

#[tokio::test]
async fn node_info_is_cleaned_before_storage() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let id = ServerId::new();
    let (_, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    // Donnees de l'agent, non fiables : caracteres de controle retires,
    // champ vide stocke sans valeur.
    let info = NodeInfo {
        hostname: "srv\u{1b}[2J-1\n".into(),
        os: String::new(),
        ..sample_node_info()
    };
    servers::record_node_info(&db, id, &info).await.unwrap();
    let row = link_columns(&db, id).await;
    assert_eq!(row.hostname.as_deref(), Some("srv[2J-1"));
    assert_eq!(row.os, None);
    assert_eq!(row.kernel.as_deref(), Some("6.12.48+deb13-amd64"));

    // Caracteres invisibles et bidirectionnels : U+202E ferait lire
    // « srv-dorp » comme « srv-prod » dans le panneau.
    let info = NodeInfo {
        hostname: "srv-\u{202E}dorp".into(),
        os: "\u{200B}Debian\u{FEFF}\u{2066}\u{E0041}\u{061C}\u{2029} 13 \u{200F}".into(),
        kernel: "\u{202A}\u{2060}".into(),
        ..sample_node_info()
    };
    servers::record_node_info(&db, id, &info).await.unwrap();
    let row = link_columns(&db, id).await;
    assert_eq!(row.hostname.as_deref(), Some("srv-dorp"));
    assert_eq!(row.os.as_deref(), Some("Debian 13"));
    assert_eq!(row.kernel, None);
}

/// Etat d'abord, informations du noeud ensuite : accepte et enregistre.
#[tokio::test]
async fn node_info_after_state_is_stored() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, mut send, _recv, _) = connect_as(&link, &identity, id, 7).await;
    let mut events = link.registry.subscribe();
    codec::write_frame(&mut send, &AgentToControl::State(running()))
        .await
        .unwrap();
    next_state(&mut events, id).await;
    codec::write_frame(&mut send, &AgentToControl::NodeInfo(sample_node_info()))
        .await
        .unwrap();
    let dbc = db.clone();
    wait_for_async("NodeInfo apres State", || {
        let db = dbc.clone();
        async move { link_columns(&db, id).await.hostname.is_some() }
    })
    .await;
    assert!(conn.close_reason().is_none());
}

/// Mise a jour de l'agent rapportee en echec par le noeud, puis agent
/// reconnecte dans la version demandee : le `NodeInfo` de la connexion
/// conclut l'action `done` (`agents::ops::reconcile_agent_update`).
#[tokio::test]
async fn node_info_reconciles_the_agent_update() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();
    let op = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO server_ops (id, server_id, kind, status, version, reported_by_server, \
         finished_at) VALUES ($1, $2, 'agent_update', 'failed', 'v0.2.0', true, now())",
    )
    .bind(op)
    .bind(id)
    .execute(&db)
    .await
    .unwrap();

    let (_conn, mut send, _recv, _) = connect_as(&link, &identity, id, 7).await;
    // `sample_node_info` : agent en 0.2.0.
    codec::write_frame(&mut send, &AgentToControl::NodeInfo(sample_node_info()))
        .await
        .unwrap();
    let dbc = db.clone();
    wait_for_async("mise a jour de l'agent rapprochee", || {
        let db = dbc.clone();
        async move {
            let status: String = sqlx::query_scalar("SELECT status FROM server_ops WHERE id = $1")
                .bind(op)
                .fetch_one(&db)
                .await
                .unwrap();
            status == "done"
        }
    })
    .await;
}

/// Reconnexion sans `NodeInfo` (agent revenu en v6) : les informations de
/// la connexion precedente sont effacees, elles ne decrivent plus l'agent.
#[tokio::test]
async fn reconnection_without_node_info_clears_previous_values() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, mut send, _recv, _) = connect_as(&link, &identity, id, 7).await;
    codec::write_frame(&mut send, &AgentToControl::NodeInfo(sample_node_info()))
        .await
        .unwrap();
    let dbc = db.clone();
    wait_for_async("NodeInfo enregistre", || {
        let db = dbc.clone();
        async move { link_columns(&db, id).await.hostname.is_some() }
    })
    .await;
    conn.close(0u32.into(), b"fin");
    wait_until("deconnexion", || !link.registry.is_connected(id)).await;

    let (_conn, _send, _recv, _) = connect_as(&link, &identity, id, 6).await;
    let dbc = db.clone();
    wait_for_async("reconnexion en v6 notee", || {
        let db = dbc.clone();
        async move { link_columns(&db, id).await.proto_version == Some(6) }
    })
    .await;
    let row = link_columns(&db, id).await;
    assert_eq!(
        (
            row.hostname,
            row.os,
            row.kernel,
            row.arch,
            row.agent_version
        ),
        (None, None, None, None, None)
    );
}

/// Une ancienne connexion qui se termine apres l'arrivee de la nouvelle
/// n'ecrase ni l'adresse, ni la version, ni `last_seen_at` de la nouvelle.
#[tokio::test]
async fn replaced_connection_does_not_overwrite_the_live_one() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (old, _old_send, _old_recv, _) = connect_as(&link, &identity, id, 7).await;
    wait_recorded(&db, id).await;
    // Nouvelle connexion du meme agent, en v6 : l'ancienne est fermee.
    let (new, _send, _recv, _) = connect_as(&link, &identity, id, 6).await;
    tokio::time::timeout(WAIT, old.closed()).await.unwrap();
    let dbc = db.clone();
    wait_for_async("nouvelle connexion notee", || {
        let db = dbc.clone();
        async move { link_columns(&db, id).await.proto_version == Some(6) }
    })
    .await;
    let live = link_columns(&db, id).await;
    // Laisse a l'ancienne connexion le temps de finir (deconnexion).
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after = link_columns(&db, id).await;
    assert_eq!(after.proto_version, Some(6));
    assert_eq!(after.last_seen, live.last_seen, "{after:?}");
    assert!(link.registry.is_connected(id));
    assert!(new.close_reason().is_none());
}

#[tokio::test]
async fn oversized_server_op_result_closes_the_link() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (conn, mut send, _recv, _) = connect_as(&link, &identity, id, 7).await;
    wait_until("connexion", || link.registry.is_connected(id)).await;
    let mut events = link.registry.subscribe();
    let mut results = link.registry.take_op_results();
    let result = AgentToControl::ServerOpResult {
        op_id: uuid::Uuid::new_v4(),
        outcome: ServerOpOutcome::Failed("e".repeat(proto::MAX_OUTCOME_TEXT + 1)),
    };
    codec::write_frame(&mut send, &result).await.unwrap();
    match tokio::time::timeout(WAIT, conn.closed()).await.unwrap() {
        ConnectionError::ApplicationClosed(close) => assert_eq!(
            close.error_code,
            quinn::VarInt::from_u32(error_code::PROTOCOL)
        ),
        other => panic!("fermeture inattendue : {other:?}"),
    }
    // Rien n'a ete diffuse aux abonnes, ni transmis au suivi des actions.
    assert!(events.try_recv().is_err());
    assert!(results.try_recv().is_err());
}

/// Issue d'action valide : au suivi des actions par son canal dedie,
/// jamais a la diffusion commune (mot de passe root).
#[tokio::test]
async fn server_op_result_goes_to_the_dedicated_channel_only() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (_conn, mut send, _recv, _) = connect_as(&link, &identity, id, PROTO_VERSION).await;
    wait_until("connexion", || link.registry.is_connected(id)).await;
    let mut events = link.registry.subscribe();
    let mut results = link.registry.take_op_results();
    let op = uuid::Uuid::new_v4();
    let result = AgentToControl::ServerOpResult {
        op_id: op,
        outcome: ServerOpOutcome::Done,
    };
    codec::write_frame(&mut send, &result).await.unwrap();
    let (server, op_id, outcome) = tokio::time::timeout(WAIT, results.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((server, op_id), (id, op));
    assert!(matches!(outcome, ServerOpOutcome::Done));
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn attached_channel_speaks_the_current_version() {
    let registry = AgentRegistry::new();
    let id = ServerId::new();
    assert_eq!(registry.version(id), None);
    let _rx = registry.attach_channel(id);
    assert_eq!(registry.version(id), Some(PROTO_VERSION));
}

#[tokio::test]
async fn reconnect_after_drop_resends_state() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let state = running();
    let mut agent = Agent::new(
        &agent_config(link.addr),
        &identity,
        fixed_state(state.clone()),
    )
    .unwrap();
    agent.retry = Duration::from_millis(50);
    // Aucune version negociee avant la premiere connexion.
    assert_eq!(agent.negotiated_version(), None);
    let agent = Arc::new(agent);
    let runner = agent.clone();
    let mut events = link.registry.subscribe();
    let (inbox_tx, mut inbox) = mpsc::channel(8);
    let (_outbox_tx, outbox) = mpsc::channel(8);
    let running_agent = tokio::spawn(async move { runner.run(inbox_tx, outbox).await });

    assert_eq!(next_state(&mut events, id).await, state);
    assert!(link.registry.is_connected(id));
    // Version negociee gardee par l'agent (envoi de `NodeInfo`, tache 3).
    assert_eq!(agent.negotiated_version(), Some(PROTO_VERSION));

    // Ordre du plan de controle recu par l'agent.
    link.registry
        .send(id, ControlToAgent::RequestMetrics)
        .unwrap();
    let received = tokio::time::timeout(WAIT, inbox.recv()).await.unwrap();
    assert_eq!(received, Some(ControlToAgent::RequestMetrics));

    // Coupure : l'agent se reconnecte et renvoie son etat.
    link.registry.disconnect(id);
    assert_eq!(next_state(&mut events, id).await, state);
    assert!(link.registry.is_connected(id));

    running_agent.abort();
}

fn sample(n: u32) -> NodeMetrics {
    NodeMetrics {
        cpu_percent: n as f32,
        mem_used_bytes: 1,
        mem_total_bytes: 2,
        disk_used_bytes: 3,
        disk_total_bytes: 4,
        net_rx_bytes: 5,
        net_tx_bytes: 6,
        containers: Vec::new(),
        components: Vec::new(),
    }
}

async fn wait_until(what: &str, cond: impl Fn() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} : delai depasse"));
}

/// Metriques hors de la file des messages : connecte, chaque mesure part
/// aussitot ; apres une coupure pendant laquelle N mesures ont ete prises, la
/// reconnexion n'en livre qu'une, la derniere, juste apres `State`.
#[tokio::test]
async fn reconnect_after_missed_ticks_delivers_at_most_one_sample() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    servers::register_local(&db, &cert_pem).await.unwrap();

    let (metrics_tx, metrics_rx) = watch::channel(None);
    let mut agent = Agent::new(
        &agent_config(link.addr),
        &identity,
        fixed_state(AgentState::default()),
    )
    .unwrap()
    .with_metrics(metrics_rx);
    agent.retry = Duration::from_millis(50);
    let mut events = link.registry.subscribe();
    let (inbox_tx, _inbox) = mpsc::channel(8);
    let (_outbox_tx, outbox) = mpsc::channel(8);
    let running_agent = tokio::spawn(async move { agent.run(inbox_tx, outbox).await });
    assert_eq!(next_state(&mut events, id).await, AgentState::default());

    // Connecte : la mesure part aussitot.
    metrics_tx.send_replace(Some(sample(1)));
    let first = tokio::time::timeout(WAIT, async {
        loop {
            if let (from, AgentToControl::Metrics(m)) = events.recv().await.unwrap()
                && from == id
            {
                return m;
            }
        }
    })
    .await
    .expect("Metrics attendu");
    assert_eq!(first, sample(1));

    // Coupure longue : agent refuse a chaque essai, dix periodes manquees.
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    link.registry.disconnect(id);
    wait_until("deconnexion", || !link.registry.is_connected(id)).await;
    for n in 2..=11 {
        metrics_tx.send_replace(Some(sample(n)));
    }
    sqlx::query("UPDATE servers SET revoked_at = NULL WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();

    // Reconnexion : State, puis une seule mesure (la derniere).
    assert_eq!(next_state(&mut events, id).await, AgentState::default());
    let mut received = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(1500), async {
        loop {
            if let (from, AgentToControl::Metrics(m)) = events.recv().await.unwrap()
                && from == id
            {
                received.push(m);
            }
        }
    })
    .await;
    assert_eq!(received, vec![sample(11)]);

    running_agent.abort();
}

/// Revocation (UPDATE puis `disconnect`) tombee entre le controle de
/// l'agent et son inscription dans le registre : la relecture faite apres
/// l'inscription la voit, l'agent n'est jamais laisse connecte.
#[tokio::test]
async fn revocation_between_check_and_attach_is_caught() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let cert = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    servers::register_local(&db, &cert.cert_pem).await.unwrap();
    let key_pem = key.key_pem();
    let client = raw_client(&ca, Some((cert.cert_pem.as_str(), key_pem)));

    let endpoint = ciphera_agent::transport::client_endpoint(link.addr).unwrap();
    let conn = tokio::time::timeout(
        WAIT,
        endpoint
            .connect_with(client, link.addr, "localhost")
            .unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    // Premier controle (a la fin de la poignee de main) passe.
    tokio::time::sleep(Duration::from_millis(500)).await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    link.registry.disconnect(id); // rien a fermer : pas encore inscrit

    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    codec::write_frame(
        &mut send,
        &AgentToControl::Hello {
            version: PROTO_VERSION,
            agent_id: id,
        },
    )
    .await
    .unwrap();
    let _ = tokio::time::timeout(WAIT, codec::read_frame::<_, ControlToAgent>(&mut recv)).await;
    match tokio::time::timeout(WAIT, conn.closed()).await {
        Ok(ConnectionError::ApplicationClosed(close)) => assert_eq!(
            close.error_code,
            quinn::VarInt::from_u32(error_code::UNAUTHORIZED),
            "{close:?}"
        ),
        Ok(other) => panic!("fermeture UNAUTHORIZED attendue : {other:?}"),
        Err(_) => panic!("agent revoque toujours connecte"),
    }
    assert!(!link.registry.is_connected(id));
}

/// Agent connecte puis revoque (`ciphera admin revoke-agent`) : le service
/// le deconnecte (`disconnect_revoked`) et sa poignee de main suivante est
/// refusee.
#[tokio::test]
async fn revoked_agent_handshake_refused() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let link = start(&db, &ca);
    let id = ServerId::new();
    let (identity, cert_pem) = identity(&ca, &ca, id);
    register_remote(&db, id, &cert_pem).await;
    let client = client_config(&identity).unwrap();
    // Point de sortie garde vivant : la connexion reste ouverte.
    let endpoint = ciphera_agent::transport::client_endpoint(link.addr).unwrap();
    let conn = tokio::time::timeout(
        WAIT,
        endpoint
            .connect_with(client.clone(), link.addr, "localhost")
            .unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    codec::write_frame(&mut send, &hello_of(id)).await.unwrap();
    let reply = tokio::time::timeout(WAIT, codec::read_frame::<_, ControlToAgent>(&mut recv))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(reply, Some(ControlToAgent::Hello { .. })));
    wait_until("agent inscrit", || link.registry.is_connected(id)).await;

    assert_eq!(
        admin::revoke_agent(&db, id).await.unwrap(),
        admin::AgentRevoke::Revoked
    );
    assert_eq!(
        transport::disconnect_revoked(&db, &link.registry)
            .await
            .unwrap(),
        vec![id]
    );
    assert!(!link.registry.is_connected(id));
    tokio::time::timeout(WAIT, conn.closed())
        .await
        .expect("connexion fermee par le plan de controle");

    let again = hello(client, link.addr, hello_of(id)).await;
    assert_app_closed(again, error_code::UNAUTHORIZED);
    assert!(!link.registry.is_connected(id));
    assert!(
        transport::disconnect_revoked(&db, &link.registry)
            .await
            .unwrap()
            .is_empty()
    );
    // Pool ferme avant la suppression de la base de test : sinon une
    // connexion encore tenue par une tache du lien la retarde.
    drop(link);
    db.close().await;
}

/// Serveur distant enregistre avec le certificat `cert_pem` (le serveur
/// local, lui, ne se revoque pas).
async fn register_remote(db: &PgPool, id: ServerId, cert_pem: &str) {
    let fingerprint = pki::fingerprint_sha256(&pki::der_from_pem(cert_pem).unwrap());
    sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) VALUES ($1, $2, 'remote', 'node', $3)",
    )
    .bind(id)
    .bind(format!("noeud-{}", id.0.simple()))
    .bind(fingerprint)
    .execute(db)
    .await
    .unwrap();
}

/// `ciphera admin revoke-agent <id>` : pose `revoked_at` une seule fois,
/// audite, refuse un identifiant inconnu et le serveur local.
#[tokio::test]
async fn admin_revoke_agent_cli() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let id = ServerId::new();
    let (_, cert_pem) = identity(&ca, &ca, id);
    register_remote(&db, id, &cert_pem).await;

    assert_eq!(
        admin::revoke_agent(&db, id).await.unwrap(),
        admin::AgentRevoke::Revoked
    );
    let first: Option<String> =
        sqlx::query_scalar("SELECT revoked_at::text FROM servers WHERE id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(first.is_some());
    assert_eq!(
        admin::revoke_agent(&db, id).await.unwrap(),
        admin::AgentRevoke::AlreadyRevoked
    );
    let second: Option<String> =
        sqlx::query_scalar("SELECT revoked_at::text FROM servers WHERE id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(first, second, "date de revocation conservee");
    let fingerprint = pki::fingerprint_sha256(&pki::der_from_pem(&cert_pem).unwrap());
    assert!(!servers::is_authorized(&db, id, &fingerprint).await.unwrap());

    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events \
         WHERE action = 'server.revoke.cli' AND detail->>'server_id' = $1",
    )
    .bind(id.to_string())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(audited, 1);

    let err = admin::revoke_agent(&db, ServerId::new()).await.unwrap_err();
    assert!(err.to_string().contains("aucun serveur"), "{err}");

    let local = ServerId::new();
    let (_, local_pem) = identity(&ca, &ca, local);
    servers::register_local(&db, &local_pem).await.unwrap();
    let err = admin::revoke_agent(&db, local).await.unwrap_err();
    assert!(err.to_string().contains("serveur local"), "{err}");
    let fingerprint = pki::fingerprint_sha256(&pki::der_from_pem(&local_pem).unwrap());
    assert!(
        servers::is_authorized(&db, local, &fingerprint)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn send_to_unconnected_server_fails() {
    let registry = AgentRegistry::new();
    assert!(matches!(
        registry.send(ServerId::new(), ControlToAgent::RequestMetrics),
        Err(SendError::NotConnected)
    ));
}

#[tokio::test]
async fn agent_enrolled_by_init_connects() {
    let (db, _guard) = common::database().await;
    let tmp = common::TempDir::new();
    let agent_dir = tmp.0.join("agent");
    control_plane::init::run(&control_plane::init::InitOptions {
        config_dir: tmp.0.clone(),
        public_ip: "203.0.113.7".parse().unwrap(),
        panel_port: 8443,
        owner: None,
        agent_dir: agent_dir.clone(),
        agent_owner: None,
        postgres_owner: None,
    })
    .unwrap();

    // Demarrage du serveur : enregistrement du serveur local (idempotent).
    let id = servers::register_local_from_dir(&db, &tmp.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        servers::register_local_from_dir(&db, &tmp.0).await.unwrap(),
        Some(id)
    );
    let kind: String = sqlx::query_scalar("SELECT kind FROM servers WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(kind, "local");

    let tls = transport::LinkTls::load(&tmp.0).unwrap();
    let endpoint = transport::bind(
        "127.0.0.1:0".parse().unwrap(),
        transport::server_config(&tls).unwrap(),
    )
    .unwrap();
    let registry = AgentRegistry::new();
    tokio::spawn(transport::serve(
        endpoint.clone(),
        registry.clone(),
        db.clone(),
    ));
    let link = Link {
        addr: endpoint.local_addr().unwrap(),
        registry,
        endpoint,
    };

    let identity = Identity::load(&agent_dir).unwrap();
    assert_eq!(identity.agent_id, id);
    let agent = Agent::new(
        &agent_config(link.addr),
        &identity,
        fixed_state(AgentState::default()),
    )
    .unwrap();
    let mut events = link.registry.subscribe();
    let (inbox_tx, _inbox) = mpsc::channel(8);
    let (_outbox_tx, outbox) = mpsc::channel(8);
    let running_agent = tokio::spawn(async move { agent.run(inbox_tx, outbox).await });
    assert_eq!(next_state(&mut events, id).await, AgentState::default());
    running_agent.abort();
}

/// Simulation du temps : certificat d'agent emis il y a 300 jours (65 jours
/// restants). A la connexion, le plan de controle le demande au signataire
/// root et en envoie un nouveau (meme cle) ; l'agent le verifie, remplace `agent.crt`, se reconnecte
/// avec lui, et l'empreinte en base est remplacee. L'ancien certificat
/// n'est plus accepte ensuite.
#[tokio::test]
async fn expiring_agent_cert_is_renewed_over_the_link() {
    let (db, _guard) = common::database().await;
    let ca = Arc::new(Ca::generate("instance").unwrap());
    let mut server = ca.issue_server_cert(&["localhost".into()]).unwrap();
    let tls = transport::LinkTls {
        ca_cert_pem: ca.cert_pem().to_string(),
        cert_pem: server.cert_pem.clone(),
        key_pem: server.key_pem.take().unwrap(),
    };
    let endpoint = transport::bind(
        "127.0.0.1:0".parse().unwrap(),
        transport::server_config(&tls).unwrap(),
    )
    .unwrap();
    let registry = AgentRegistry::new();
    // Plan de controle sans la cle de la CA : demandes au signataire root,
    // simule ici par une boucle sur `sign_requests` (le `.path` en vrai).
    let config = common::TempDir::new();
    let data = common::TempDir::new();
    std::fs::create_dir_all(config.0.join("ca")).unwrap();
    std::fs::write(config.0.join(transport::CA_CRT), ca.cert_pem()).unwrap();
    let renewals = Arc::new(Renewals::new(&config.0, &data.0));
    tokio::spawn(transport::serve_with_renewal(
        endpoint.clone(),
        registry.clone(),
        db.clone(),
        Some(renewals),
    ));
    let root_config = common::TempDir::new();
    std::fs::create_dir_all(root_config.0.join("ca")).unwrap();
    std::fs::write(root_config.0.join(transport::CA_CRT), ca.cert_pem()).unwrap();
    let key_path = root_config.0.join(control_plane::agents::certs::CA_KEY);
    std::fs::write(&key_path, ca.key_pem().as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let signer_db = db.clone();
    let signer_data = data.0.clone();
    let signer_task = tokio::spawn(async move {
        loop {
            let _ = signer::sign_requests(&signer_db, &root_config.0, &signer_data).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let link = Link {
        addr: endpoint.local_addr().unwrap(),
        registry,
        endpoint,
    };

    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let now = control_plane::agents::certs::now_unix();
    let day = 86_400;
    let old = ca
        .issue_agent_cert_between(id, key.public_key_der(), now - 300 * day, now + 65 * day)
        .unwrap();
    servers::register_local(&db, &old.cert_pem).await.unwrap();
    let tmp = common::TempDir::new();
    std::fs::write(tmp.0.join("agent.crt"), &old.cert_pem).unwrap();
    let identity = Identity::from_pem(
        old.cert_pem.as_bytes(),
        key.key_pem().as_bytes(),
        ca.cert_pem().as_bytes(),
    )
    .unwrap();
    let mut cfg = agent_config(link.addr);
    cfg.dir = tmp.0.clone();
    let mut agent = Agent::new(&cfg, &identity, fixed_state(running())).unwrap();
    agent.retry = Duration::from_millis(50);
    let mut events = link.registry.subscribe();
    let (inbox_tx, _inbox) = mpsc::channel(8);
    let (_outbox_tx, outbox) = mpsc::channel(8);
    let running_agent = tokio::spawn(async move { agent.run(inbox_tx, outbox).await });

    // Premiere connexion (ancien certificat), puis reconnexion (nouveau).
    next_state(&mut events, id).await;
    next_state(&mut events, id).await;
    let current: (String, Option<String>) =
        sqlx::query_as("SELECT cert_fingerprint, next_cert_fingerprint FROM servers WHERE id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    let written = std::fs::read_to_string(tmp.0.join("agent.crt")).unwrap();
    assert_ne!(written, old.cert_pem, "agent.crt remplace");
    let new_der = pki::der_from_pem(&written).unwrap();
    assert_eq!(pki::agent_id_from_cert(&new_der), Some(id));
    assert_eq!(
        pki::public_key_der(&new_der).unwrap(),
        key.public_key_der(),
        "meme cle"
    );
    assert_eq!(pki::renewal_due(&new_der, now), Some(false));
    assert_eq!(
        current.0,
        pki::fingerprint_sha256(&new_der),
        "empreinte remplacee"
    );
    assert_eq!(current.1, None);
    assert!(link.registry.is_connected(id));

    // L'ancien certificat n'ouvre plus le lien.
    let old_identity = Identity::from_pem(
        old.cert_pem.as_bytes(),
        key.key_pem().as_bytes(),
        ca.cert_pem().as_bytes(),
    )
    .unwrap();
    running_agent.abort();
    signer_task.abort();
    let result = hello(
        client_config(&old_identity).unwrap(),
        link.addr,
        hello_of(id),
    )
    .await;
    assert_app_closed(result, error_code::UNAUTHORIZED);
}

/// Certificat renouvele refuse par l'agent (autre cle) : rien n'est ecrit
/// et l'ancien reste accepte.
#[tokio::test]
async fn renewed_cert_with_another_key_is_refused_by_the_agent() {
    let ca = Ca::generate("instance").unwrap();
    let id = ServerId::new();
    let (identity, _) = identity(&ca, &ca, id);
    let other = pki::AgentKey::generate().unwrap();
    let foreign = ca.issue_agent_cert(id, other.public_key_der()).unwrap();
    let now = control_plane::agents::certs::now_unix();
    assert_eq!(
        identity.check_renewed(&foreign.cert_pem, now).unwrap_err(),
        "cle publique differente"
    );
    let other_id = ca
        .issue_agent_cert(ServerId::new(), other.public_key_der())
        .unwrap();
    assert!(identity.check_renewed(&other_id.cert_pem, now).is_err());
}

/// Attente (30 s au plus) d'une condition asynchrone.
async fn wait_for_async<F, Fut>(what: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    tokio::time::timeout(Duration::from_secs(30), async {
        while !cond().await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} : delai depasse"));
}

async fn issuer_of(db: &PgPool, id: ServerId) -> Option<Vec<u8>> {
    sqlx::query_scalar("SELECT cert_issuer_fingerprint FROM servers WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

/// Rotation de la CA (`ciphera admin rotate-ca`), plan de controle et agent
/// en memoire, signataire root et relecture des CA comme le service :
/// avant, l'agent presente un certificat de l'ancienne CA ; pendant, il
/// recoit les deux CA puis un certificat de la nouvelle (meme cle) et reste
/// connecte ; apres `--finish`, le lien est re-signe par la nouvelle CA,
/// l'agent ne garde qu'elle et reste connecte ; un certificat de l'ancienne
/// CA n'ouvre plus le lien.
#[tokio::test]
async fn rotation_keeps_agent_connected() {
    use control_plane::agents::{certs, rotation};
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("Ciphera CA").unwrap();
    // Dossier de configuration commun au service et au signataire (root).
    let config = common::TempDir::new();
    for sub in ["ca", "tls", "agents"] {
        std::fs::create_dir_all(config.0.join(sub)).unwrap();
    }
    std::fs::write(config.0.join(transport::CA_CRT), ca.cert_pem()).unwrap();
    let key_path = config.0.join(certs::CA_KEY);
    std::fs::write(&key_path, ca.key_pem().as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    for (crt, key) in certs::OWN_CERTS {
        let mut b = ca.issue_server_cert(&["localhost".into()]).unwrap();
        std::fs::write(config.0.join(crt), &b.cert_pem).unwrap();
        std::fs::write(config.0.join(key), b.key_pem.take().unwrap().as_bytes()).unwrap();
    }
    let data = common::TempDir::new();
    let endpoint = transport::bind(
        "127.0.0.1:0".parse().unwrap(),
        transport::server_config(&transport::LinkTls::load(&config.0).unwrap()).unwrap(),
    )
    .unwrap();
    let registry = AgentRegistry::new();
    let renewals = Arc::new(Renewals::new(&config.0, &data.0));
    tokio::spawn(transport::serve_with_renewal(
        endpoint.clone(),
        registry.clone(),
        db.clone(),
        Some(renewals),
    ));
    // Signataire root (le `.path` en vrai) et relecture des CA (boucle de
    // renouvellement du service).
    let (signer_db, signer_config, signer_data) = (db.clone(), config.0.clone(), data.0.clone());
    let signer_task = tokio::spawn(async move {
        loop {
            let _ = signer::sign_requests(&signer_db, &signer_config, &signer_data).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let (watch_endpoint, watch_registry, watch_config) =
        (endpoint.clone(), registry.clone(), config.0.clone());
    let watch_task = tokio::spawn(async move {
        let mut trust = transport::TrustWatch::new(&watch_config);
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if trust.changed() {
                transport::apply_trust_change(&watch_endpoint, &watch_config, &watch_registry)
                    .unwrap();
            }
        }
    });
    let link = Link {
        addr: endpoint.local_addr().unwrap(),
        registry,
        endpoint,
    };

    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let cert = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    servers::register_local(&db, &cert.cert_pem).await.unwrap();
    let agent_dir = common::TempDir::new();
    std::fs::write(agent_dir.0.join("agent.crt"), &cert.cert_pem).unwrap();
    std::fs::write(agent_dir.0.join("ca.crt"), ca.cert_pem()).unwrap();
    let identity = Identity::from_pem(
        cert.cert_pem.as_bytes(),
        key.key_pem().as_bytes(),
        ca.cert_pem().as_bytes(),
    )
    .unwrap();
    let mut cfg = agent_config(link.addr);
    cfg.dir = agent_dir.0.clone();
    let mut agent = Agent::new(&cfg, &identity, fixed_state(running())).unwrap();
    agent.retry = Duration::from_millis(50);
    let (inbox_tx, _inbox) = mpsc::channel(8);
    let (_outbox_tx, outbox) = mpsc::channel(8);
    let running_agent = tokio::spawn(async move { agent.run(inbox_tx, outbox).await });
    let der = |pem: &str| pki::der_from_pem(pem).unwrap();
    let agent_file = |name: &str| std::fs::read_to_string(agent_dir.0.join(name)).unwrap();

    // Avant : certificat de l'ancienne CA, note a la connexion.
    let old_sha = pki::sha256(&der(ca.cert_pem()));
    wait_for_async("agent connecte (ancienne CA)", || async {
        link.registry.is_connected(id) && issuer_of(&db, id).await.as_ref() == Some(&old_sha)
    })
    .await;

    // Pendant : nouvelle CA, l'agent passe a elle de lui-meme.
    rotation::start(&config.0).unwrap();
    let next_pem = std::fs::read_to_string(config.0.join(transport::CA_NEXT_CRT)).unwrap();
    let next_der = der(&next_pem);
    let next_sha = pki::sha256(&next_der);
    wait_for_async("certificat de la nouvelle CA presente", || async {
        link.registry.is_connected(id) && issuer_of(&db, id).await.as_ref() == Some(&next_sha)
    })
    .await;
    let renewed = der(&agent_file("agent.crt"));
    assert!(pki::issued_by(&next_der, &renewed));
    assert_eq!(pki::public_key_der(&renewed).unwrap(), key.public_key_der());
    assert_eq!(
        pki::ders_from_pem(&agent_file("ca.crt")),
        vec![der(ca.cert_pem()), next_der.clone()],
        "l'agent se fie aux deux CA"
    );
    assert!(
        rotation::status(&db, &config.0)
            .await
            .unwrap()
            .remaining
            .is_empty()
    );

    // Apres `--finish` : la nouvelle CA seule, des deux cotes.
    rotation::finish(&db, &config.0).await.unwrap();
    wait_for_async("agent sur la nouvelle CA seule", || async {
        link.registry.is_connected(id)
            && std::fs::read_to_string(agent_dir.0.join("ca.crt"))
                .is_ok_and(|pem| pki::ders_from_pem(&pem) == vec![next_der.clone()])
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(config.0.join(transport::CA_CRT)).unwrap(),
        next_pem
    );
    assert!(pki::issued_by(
        &next_der,
        &der(&std::fs::read_to_string(config.0.join(transport::LINK_CRT)).unwrap())
    ));
    // Un certificat de l'ancienne CA n'ouvre plus le lien (refus TLS).
    let stale = Identity::from_pem(
        cert.cert_pem.as_bytes(),
        key.key_pem().as_bytes(),
        next_pem.as_bytes(),
    )
    .unwrap();
    running_agent.abort();
    signer_task.abort();
    watch_task.abort();
    let result = hello(client_config(&stale).unwrap(), link.addr, hello_of(id)).await;
    assert_tls_rejected(result);
}

// --- Ouverture du lien (tache 8) : ecoute en boucle locale permanente et
// budgets des poignees de main.

/// Serveur de lien avec `limits` sur les adresses donnees ; port commun
/// choisi par le noyau.
fn start_on(
    db: &PgPool,
    ca: &Ca,
    listeners: &[shared::config::AgentLinkListen],
    limits: transport::LinkLimits,
) -> (Vec<Endpoint>, AgentRegistry) {
    let mut server = ca.issue_server_cert(&["localhost".into()]).unwrap();
    let tls = transport::LinkTls {
        ca_cert_pem: ca.cert_pem().to_string(),
        cert_pem: server.cert_pem.clone(),
        key_pem: server.key_pem.take().unwrap(),
    };
    let endpoints =
        transport::bind_listeners(listeners, &transport::server_config(&tls).unwrap()).unwrap();
    let registry = AgentRegistry::new();
    tokio::spawn(transport::serve_endpoints(
        endpoints.clone(),
        registry.clone(),
        db.clone(),
        None,
        limits,
    ));
    (endpoints, registry)
}

/// Verificateur client qui bloque son fil `delay` (poignee de main laissee
/// en plan) apres l'avoir signale sur `entered`.
#[derive(Debug)]
struct StallingVerifier {
    entered: std::sync::mpsc::Sender<()>,
    delay: Duration,
}

impl rustls::client::danger::ServerCertVerifier for StallingVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let _ = self.entered.send(());
        std::thread::sleep(self.delay);
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        shared::tls::provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Issue d'une poignee de main laissee en plan.
#[derive(Debug, PartialEq)]
enum Stalled {
    /// Le serveur a repondu (sa place est prise), puis le client a bloque.
    Started,
    /// Echec avant le blocage du client (refus attendu : `CONNECTION_REFUSED`).
    Refused(String),
}

/// Client sans certificat, parti de `from`, qui bloque `delay` a la
/// verification du serveur. Tourne sur son propre fil (le blocage ne gele
/// pas le test). Renvoie l'issue observee et le resultat final.
async fn stalled_handshake(
    from: SocketAddr,
    to: SocketAddr,
    delay: Duration,
) -> (
    Stalled,
    std::thread::JoinHandle<Result<(), ConnectionError>>,
) {
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (refused_tx, refused_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let mut tls =
                rustls::ClientConfig::builder_with_provider(Arc::new(shared::tls::provider()))
                    .with_protocol_versions(&[&rustls::version::TLS13])
                    .unwrap()
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(StallingVerifier {
                        entered: entered_tx,
                        delay,
                    }))
                    .with_no_client_auth();
            tls.alpn_protocols = vec![ALPN.to_vec()];
            let client =
                quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).unwrap()));
            let endpoint = Endpoint::client(from).unwrap();
            let result = match endpoint
                .connect_with(client, to, "localhost")
                .unwrap()
                .await
            {
                Ok(conn) => Err(conn.closed().await),
                Err(e) => {
                    let _ = refused_tx.send(format!("{e:?}"));
                    Err(e)
                }
            };
            endpoint.close(0u32.into(), b"");
            result
        })
    });
    let outcome = loop {
        if entered_rx.try_recv().is_ok() {
            break Stalled::Started;
        }
        if let Ok(e) = refused_rx.try_recv() {
            break Stalled::Refused(e);
        }
        assert!(!handle.is_finished(), "client termine sans issue");
        // Le serveur tourne sur le meme fil que le test : ceder la main.
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    (outcome, handle)
}

fn is_refused(e: &ConnectionError) -> bool {
    matches!(e, ConnectionError::ConnectionClosed(close)
        if close.error_code == quinn::TransportErrorCode::CONNECTION_REFUSED)
}

/// Agent enregistre (serveur local de la base de test).
async fn registered_agent(db: &PgPool, ca: &Ca) -> (ServerId, Identity) {
    let id = ServerId::new();
    let (identity, cert_pem) = identity(ca, ca, id);
    servers::register_local(db, &cert_pem).await.unwrap();
    (id, identity)
}

/// `Hello` accepte par le plan de controle ; la connexion est rendue (la
/// garder ouverte garde l'agent connecte).
async fn hello_accepted(identity: &Identity, id: ServerId, addr: SocketAddr) -> quinn::Connection {
    let (conn, reply) = hello(client_config(identity).unwrap(), addr, hello_of(id))
        .await
        .unwrap_or_else(|e| panic!("connexion a {addr} refusee : {e:?}"));
    assert_eq!(
        reply,
        Some(ControlToAgent::Hello {
            version: PROTO_VERSION
        })
    );
    conn
}

async fn agent_hello_ok(db: &PgPool, ca: &Ca, addr: SocketAddr) -> (ServerId, quinn::Connection) {
    let (id, identity) = registered_agent(db, ca).await;
    let conn = hello_accepted(&identity, id, addr).await;
    (id, conn)
}

/// I1 : le lien ouvert sur une autre adresse ecoute toujours sur
/// 127.0.0.1, ou l'agent local se connecte (meme port, meme registre).
#[tokio::test]
async fn local_agent_still_connects_over_loopback_when_the_link_is_bound_elsewhere() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    // Adresse autre que 127.0.0.1 (127.0.0.2 : joignable sur toute machine
    // de test ; meme chemin qu'une adresse publique precise).
    let listeners = shared::config::agent_link_listeners("127.0.0.2".parse().unwrap(), 0);
    let (endpoints, registry) = start_on(&db, &ca, &listeners, transport::LinkLimits::default());
    assert_eq!(endpoints.len(), 2);
    let port = endpoints[0].local_addr().unwrap().port();
    assert_ne!(port, 0);
    let addrs: Vec<SocketAddr> = endpoints.iter().map(|e| e.local_addr().unwrap()).collect();
    assert_eq!(
        addrs,
        vec![
            SocketAddr::from(([127, 0, 0, 1], port)),
            SocketAddr::from(([127, 0, 0, 2], port))
        ]
    );
    // L'agent local, sur 127.0.0.1 ; puis le meme agent par l'autre adresse
    // (meme registre).
    let (id, identity) = registered_agent(&db, &ca).await;
    let conn = hello_accepted(&identity, id, SocketAddr::from(([127, 0, 0, 1], port))).await;
    assert!(registry.is_connected(id));
    conn.close(0u32.into(), b"");
    wait_until("agent deconnecte", || !registry.is_connected(id)).await;
    let conn = hello_accepted(&identity, id, SocketAddr::from(([127, 0, 0, 2], port))).await;
    assert!(registry.is_connected(id));
    drop(conn);
    for e in endpoints {
        e.close(0u32.into(), b"fin du test");
    }
}

/// I2 (a) : une poignee de main qui traine est fermee apres le delai, et
/// sa place rendue (une seule place ici).
#[tokio::test]
async fn stalled_handshake_is_closed_after_the_timeout() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let limits = transport::LinkLimits {
        handshake_timeout: Duration::from_millis(800),
        max_pending_loopback: 1,
        ..transport::LinkLimits::default()
    };
    let listeners = shared::config::agent_link_listeners("127.0.0.1".parse().unwrap(), 0);
    let (endpoints, _registry) = start_on(&db, &ca, &listeners, limits);
    let addr = endpoints[0].local_addr().unwrap();

    let started = std::time::Instant::now();
    let (outcome, stalled) =
        stalled_handshake("127.0.0.1:0".parse().unwrap(), addr, Duration::from_secs(4)).await;
    assert_eq!(outcome, Stalled::Started, "client bloque attendu");
    // Place unique prise : un second client est refuse.
    let (second, second_done) =
        stalled_handshake("127.0.0.1:0".parse().unwrap(), addr, Duration::from_secs(4)).await;
    assert!(matches!(second, Stalled::Refused(_)), "{second:?}");
    assert!(is_refused(&second_done.join().unwrap().unwrap_err()));
    // Apres le delai (et avant la fin du blocage du client), la place est
    // rendue : un agent legitime passe.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    agent_hello_ok(&db, &ca, addr).await;
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    // Le client bloque trouve ensuite sa connexion fermee.
    let result = tokio::task::spawn_blocking(move || stalled.join().unwrap())
        .await
        .unwrap();
    assert!(result.is_err());
    for e in endpoints {
        e.close(0u32.into(), b"fin du test");
    }
}

/// I2 (b) : plafond par adresse source ; les poignees inachevees d'une
/// adresse n'empechent pas un agent venu d'une autre de se connecter.
/// Budget de la boucle locale desactive pour exercer le chemin public avec
/// des adresses 127.0.0.x.
#[tokio::test]
async fn pending_handshakes_from_one_address_do_not_block_an_agent() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let limits = transport::LinkLimits {
        max_pending_per_source: 2,
        max_pending: 8,
        loopback_has_own_budget: false,
        ..transport::LinkLimits::default()
    };
    let listeners = shared::config::agent_link_listeners("127.0.0.1".parse().unwrap(), 0);
    let (endpoints, registry) = start_on(&db, &ca, &listeners, limits);
    let addr = endpoints[0].local_addr().unwrap();
    let attacker: SocketAddr = "127.0.0.2:0".parse().unwrap();

    let mut stalled = Vec::new();
    for _ in 0..2 {
        let (outcome, h) = stalled_handshake(attacker, addr, Duration::from_secs(3)).await;
        assert_eq!(outcome, Stalled::Started, "client bloque attendu");
        stalled.push(h);
    }
    // Troisieme depuis la meme adresse : refusee (plafond par adresse).
    let (third, third_done) = stalled_handshake(attacker, addr, Duration::from_secs(3)).await;
    assert!(matches!(third, Stalled::Refused(_)), "{third:?}");
    assert!(is_refused(&third_done.join().unwrap().unwrap_err()));
    // Un agent venu d'une autre adresse passe pendant ce temps.
    let (id, _conn) = agent_hello_ok(&db, &ca, addr).await;
    assert!(registry.is_connected(id));
    for e in endpoints {
        e.close(0u32.into(), b"fin du test");
    }
    tokio::task::spawn_blocking(move || {
        for h in stalled {
            let _ = h.join();
        }
    })
    .await
    .unwrap();
}
