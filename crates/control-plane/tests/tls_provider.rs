//! `main` de `ciphera` (plan de controle) : fournisseur TLS commun installe
//! en premier (aws-lc-rs, X25519MLKEM768 en tete), avant le panneau HTTPS
//! (axum-server prend le fournisseur par defaut du processus), le lien QUIC
//! des agents, GitHub, la verification des mises a jour et SMTP.

use rustls::NamedGroup;

#[test]
fn main_installs_the_shared_provider_first() {
    shared::tls::check_main_source(include_str!("../src/main.rs")).unwrap();
}

#[test]
fn tls_builders_take_the_shared_provider_after_install() {
    shared::tls::install().unwrap();
    shared::tls::install().unwrap();
    let ca = pki::Ca::generate("test").unwrap();
    let bundle = ca.issue_server_cert(&["localhost".to_string()]).unwrap();
    use rustls::pki_types::pem::PemObject;
    let chain = vec![
        rustls::pki_types::CertificateDer::from_pem_slice(bundle.cert_pem.as_bytes()).unwrap(),
    ];
    let key = rustls::pki_types::PrivateKeyDer::from_pem_slice(bundle.key_pem.unwrap().as_bytes())
        .unwrap();
    let server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
    assert_eq!(
        server.crypto_provider().kx_groups[0].name(),
        NamedGroup::X25519MLKEM768
    );
}
