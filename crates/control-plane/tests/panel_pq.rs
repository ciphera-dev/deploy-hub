//! HTTPS du panneau et echange de cles post-quantique : la configuration
//! chargee comme au demarrage (`tls::load`, certificat du panneau ecrit par
//! `ciphera init`) prend le fournisseur commun installe en tete de `main`.
//! Un client limite a X25519MLKEM768 le negocie ; un client classique
//! (X25519 seul) se connecte toujours.

use std::net::SocketAddr;
use std::sync::Arc;

use rustls::NamedGroup;
use rustls::crypto::CryptoProvider;
use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use shared::config::Config;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Panel {
    addr: SocketAddr,
    ca_pem: String,
    dir: std::path::PathBuf,
}

impl Drop for Panel {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Panneau HTTPS sur un port libre, certificat emis par une CA jetable.
async fn panel() -> Panel {
    // Ce que fait `main` avant tout usage de TLS.
    shared::tls::install().expect("fournisseur commun");
    let dir = std::env::temp_dir().join(format!("ciphera-panel-pq-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("tls")).unwrap();
    let ca = pki::Ca::generate("test").unwrap();
    let bundle = ca.issue_server_cert(&["localhost".to_string()]).unwrap();
    std::fs::write(dir.join("tls/panel.crt"), &bundle.cert_pem).unwrap();
    std::fs::write(
        dir.join("tls/panel.key"),
        bundle.key_pem.as_deref().unwrap().as_bytes(),
    )
    .unwrap();
    let d = dir.to_string_lossy().into_owned();
    let cfg = Config::from_lookup(|name| match name {
        "CIPHERA_CONFIG_DIR" => Some(d.clone()),
        "CIPHERA_DATABASE_URL" => Some("postgres://u@localhost/db".into()),
        _ => None,
    })
    .unwrap();
    let tls = control_plane::tls::load(&cfg).await.unwrap();
    let handle = axum_server::Handle::new();
    let router = axum::Router::new().route("/", axum::routing::get(|| async { "ok" }));
    tokio::spawn(
        axum_server::bind_rustls("127.0.0.1:0".parse().unwrap(), tls)
            .handle(handle.clone())
            .serve(router.into_make_service()),
    );
    let addr = handle.listening().await.expect("adresse d'ecoute");
    Panel {
        addr,
        ca_pem: ca.cert_pem().to_string(),
        dir,
    }
}

/// GET / avec un client rustls limite au fournisseur donne ; rend le groupe
/// negocie et la reponse, ou l'erreur de poignee de main.
async fn get(panel: &Panel, provider: CryptoProvider) -> Result<(NamedGroup, String), String> {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(panel.ca_pem.as_bytes()).unwrap())
        .unwrap();
    let client = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = TcpStream::connect(panel.addr).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(client))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .map_err(|e| e.to_string())?;
    let group = tls
        .get_ref()
        .1
        .negotiated_key_exchange_group()
        .expect("groupe negocie")
        .name();
    tls.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut raw = Vec::new();
    let _ = tls.read_to_end(&mut raw).await;
    Ok((group, String::from_utf8_lossy(&raw).into_owned()))
}

fn only(group: &'static dyn rustls::crypto::SupportedKxGroup) -> CryptoProvider {
    CryptoProvider {
        kx_groups: vec![group],
        ..aws_lc_rs::default_provider()
    }
}

#[tokio::test]
async fn pq_only_client_negotiates_x25519mlkem768() {
    let panel = panel().await;
    let (group, body) = get(&panel, only(kx_group::X25519MLKEM768))
        .await
        .expect("client PQ seul accepte");
    assert_eq!(group, NamedGroup::X25519MLKEM768);
    assert!(body.starts_with("HTTP/1.1 200"), "{body}");
}

#[tokio::test]
async fn classical_client_still_connects_with_x25519() {
    let panel = panel().await;
    let (group, body) = get(&panel, only(kx_group::X25519))
        .await
        .expect("client classique accepte");
    assert_eq!(group, NamedGroup::X25519);
    assert!(body.starts_with("HTTP/1.1 200"), "{body}");
}
