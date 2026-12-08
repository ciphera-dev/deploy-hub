//! Un fournisseur par defaut deja installe par quelqu'un d'autre (Pingora
//! installe ring s'il passe en premier) est signale, pas accepte en silence.
#![cfg(feature = "tls")]

use rustls::crypto::{CryptoProvider, aws_lc_rs};

#[test]
fn install_reports_a_foreign_default_provider() {
    // Groupes dans l'ordre d'aws-lc-rs par defaut (X25519 d'abord) : ce
    // n'est pas le fournisseur commun.
    CryptoProvider::install_default(aws_lc_rs::default_provider()).unwrap();
    let err = shared::tls::install().unwrap_err();
    assert!(err.to_string().contains("X25519MLKEM768"), "{err}");
}
