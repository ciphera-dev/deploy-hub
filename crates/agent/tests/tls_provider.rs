//! `main` de `ciphera-agent` : fournisseur TLS commun installe en premier
//! (aws-lc-rs, X25519MLKEM768 en tete), avant le lien QUIC du plan de
//! controle.

use rustls::NamedGroup;

#[test]
fn main_installs_the_shared_provider_first() {
    shared::tls::check_main_source(include_str!("../src/main.rs")).unwrap();
}

#[test]
fn tls_builders_take_the_shared_provider_after_install() {
    shared::tls::install().unwrap();
    shared::tls::install().unwrap();
    let client = rustls::ClientConfig::builder()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    assert_eq!(
        client.crypto_provider().kx_groups[0].name(),
        NamedGroup::X25519MLKEM768
    );
}
