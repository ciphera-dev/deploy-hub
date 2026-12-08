//! `main` de `ciphera-proxy` : fournisseur TLS commun installe en premier
//! (aws-lc-rs, X25519MLKEM768 en tete). Pingora installe ring s'il passe le
//! premier ; installe apres, il ne remplace rien.

use rustls::NamedGroup;

#[test]
fn main_installs_the_shared_provider_first() {
    shared::tls::check_main_source(include_str!("../src/main.rs")).unwrap();
}

#[test]
fn shared_provider_stays_the_default_after_pingora() {
    shared::tls::install().unwrap();
    // Ce que fait `TlsSettings::build` de Pingora (resultat ignore).
    #[cfg(unix)]
    pingora::tls::install_default_crypto_provider();
    shared::tls::install().unwrap();
    let client = rustls::ClientConfig::builder()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    assert_eq!(
        client.crypto_provider().kx_groups[0].name(),
        NamedGroup::X25519MLKEM768
    );
}
