//! Question 1(d) : features rustls `ring` ET `aws_lc_rs` dans le meme binaire.
//! Sans argument : `ClientConfig::builder()` sans fournisseur installe -> panique.
//! Avec `--install` : `CryptoProvider::install_default(aws-lc-rs)` en tete de main,
//! puis un second install (comme pingora_rustls::install_default_crypto_provider,
//! qui fait `let _ = CryptoProvider::install_default(ring)`) est sans effet.
use rustls::crypto::{aws_lc_rs, ring, CryptoProvider};

fn main() {
    if std::env::args().any(|a| a == "--install") {
        aws_lc_rs::default_provider()
            .install_default()
            .expect("premier install");
        // Ce que fait Pingora ensuite (premier arrive, premier servi) :
        let second = CryptoProvider::install_default(ring::default_provider());
        println!("second install_default(ring) -> is_err = {}", second.is_err());
    }
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    let groups: Vec<_> = cfg.crypto_provider().kx_groups.iter().map(|g| g.name()).collect();
    println!("ClientConfig::builder() -> groupes {groups:?}");
}
