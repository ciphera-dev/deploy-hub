use std::io::{Read, Write};
use std::sync::Arc;

use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};

// Avec `--pq` (feature aws) : X25519MLKEM768 seul des deux cotes ; le
// programme echoue si un autre groupe est negocie (essai CI musl).
#[cfg(feature = "aws")]
fn provider() -> rustls::crypto::CryptoProvider {
    let mut p = rustls::crypto::aws_lc_rs::default_provider();
    if std::env::args().any(|a| a == "--pq") {
        p.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768];
    }
    p
}
#[cfg(all(not(feature = "aws"), not(feature = "b")))]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

#[cfg(feature = "b")]
#[path = "../../essai/src/hybride.rs"]
mod hybride;

// Voie B : groupe maison en tete, puis les groupes de ring ; `--pq` = maison seul.
#[cfg(all(not(feature = "aws"), feature = "b"))]
fn provider() -> rustls::crypto::CryptoProvider {
    let mut p = rustls::crypto::ring::default_provider();
    p.kx_groups.insert(0, hybride::X25519MLKEM768_MAISON);
    if std::env::args().any(|a| a == "--pq") {
        p.kx_groups.truncate(1);
    }
    p
}

fn main() {
    let p = Arc::new(provider());
    let c = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = c.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(c.signing_key.serialize_der()));
    let mut roots = RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let cc = ClientConfig::builder_with_provider(p.clone()).with_safe_default_protocol_versions().unwrap()
        .with_root_certificates(roots).with_no_client_auth();
    let sc = ServerConfig::builder_with_provider(p).with_safe_default_protocol_versions().unwrap()
        .with_no_client_auth().with_single_cert(vec![cert], key).unwrap();
    let mut cl = ClientConnection::new(Arc::new(cc), ServerName::try_from("localhost").unwrap()).unwrap();
    let mut sv = ServerConnection::new(Arc::new(sc)).unwrap();
    while cl.is_handshaking() || sv.is_handshaking() {
        let mut b = Vec::new();
        while cl.wants_write() { cl.write_tls(&mut b).unwrap(); }
        let mut r = &b[..]; while !r.is_empty() { sv.read_tls(&mut r).unwrap(); }
        sv.process_new_packets().unwrap();
        let mut b = Vec::new();
        while sv.wants_write() { sv.write_tls(&mut b).unwrap(); }
        let mut r = &b[..]; while !r.is_empty() { cl.read_tls(&mut r).unwrap(); }
        cl.process_new_packets().unwrap();
    }
    cl.writer().write_all(b"ok").unwrap();
    let mut b = Vec::new();
    while cl.wants_write() { cl.write_tls(&mut b).unwrap(); }
    let mut r = &b[..]; while !r.is_empty() { sv.read_tls(&mut r).unwrap(); }
    sv.process_new_packets().unwrap();
    let mut got = [0u8; 2];
    sv.reader().read_exact(&mut got).unwrap();
    let groupe = cl.negotiated_key_exchange_group().map(|g| g.name());
    let groupe_serveur = sv.negotiated_key_exchange_group().map(|g| g.name());
    println!("groupe = {groupe:?}");
    // `--pq` : code de sortie non nul si l'un des deux cotes n'a pas
    // negocie X25519MLKEM768 (une poignee de main ratee panique deja : 101).
    if std::env::args().any(|a| a == "--pq") {
        let pq = Some(rustls::NamedGroup::X25519MLKEM768);
        if groupe != pq || groupe_serveur != pq {
            eprintln!("ECHEC : X25519MLKEM768 attendu, client {groupe:?}, serveur {groupe_serveur:?}");
            std::process::exit(1);
        }
    }
}

