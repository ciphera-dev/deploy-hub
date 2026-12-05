//! Question 5 : reproduit le chemin exact de pingora-core 0.9.1
//! (listeners/tls/rustls/mod.rs:57-62, TlsSettings::build) apres installation
//! d'aws-lc-rs comme fournisseur par defaut du processus.
use pingora_rustls::{version, CryptoProvider, ServerConfig};

fn main() {
    let avant = CryptoProvider::get_default().is_some();
    if std::env::args().any(|a| a == "--aws") {
        rustls::crypto::aws_lc_rs::default_provider()
            .install_default()
            .expect("install aws-lc-rs");
    }
    // Ce que fait TlsSettings::build() :
    pingora_rustls::install_default_crypto_provider();
    let builder = ServerConfig::builder_with_protocol_versions(&[&version::TLS12, &version::TLS13]);
    let groups: Vec<_> = builder.crypto_provider().kx_groups.iter().map(|g| g.name()).collect();
    println!("defaut avant = {avant} ; groupes du ServerConfig Pingora = {groups:?}");
    // Meme chose cote connecteur amont (connectors/tls/rustls/mod.rs:65,96).
    let cb = pingora_rustls::ClientConfig::builder_with_protocol_versions(&[&version::TLS12, &version::TLS13]);
    let cgroups: Vec<_> = cb.crypto_provider().kx_groups.iter().map(|g| g.name()).collect();
    println!("groupes du ClientConfig Pingora (amont) = {cgroups:?}");
}
