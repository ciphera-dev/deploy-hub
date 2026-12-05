//! Outils communs de l'essai PQ0 (projet jetable, hors depot Ciphera).

pub mod hybride;

use std::sync::Arc;

use rustls::crypto::{CryptoProvider, SupportedKxGroup};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, NamedGroup, RootCertStore, ServerConfig, ServerConnection};

/// Certificat auto-signe ECDSA P-256 pour « localhost » (comme la PKI Ciphera).
pub struct Ident {
    pub cert: CertificateDer<'static>,
    pub key: PrivatePkcs8KeyDer<'static>,
}

pub fn ident() -> Ident {
    let c = rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("rcgen");
    Ident {
        cert: c.cert.der().clone(),
        key: PrivatePkcs8KeyDer::from(c.signing_key.serialize_der()),
    }
}

/// Copie du fournisseur avec la seule liste de groupes donnee.
pub fn with_groups(base: CryptoProvider, groups: Vec<&'static dyn SupportedKxGroup>) -> Arc<CryptoProvider> {
    let mut p = base;
    p.kx_groups = groups;
    Arc::new(p)
}

pub fn server_cfg(p: Arc<CryptoProvider>, id: &Ident) -> ServerConfig {
    ServerConfig::builder_with_provider(p)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("tls13")
        .with_no_client_auth()
        .with_single_cert(vec![id.cert.clone()], PrivateKeyDer::Pkcs8(id.key.clone_key()))
        .expect("cert")
}

pub fn client_cfg(p: Arc<CryptoProvider>, id: &Ident) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    roots.add(id.cert.clone()).expect("root");
    ClientConfig::builder_with_provider(p)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("tls13")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// Resultat d'une poignee de main en memoire.
#[derive(Debug)]
pub struct Bilan {
    pub client_group: Option<NamedGroup>,
    pub server_group: Option<NamedGroup>,
    /// Taille des enregistrements TLS du premier vol client (ClientHello).
    pub first_flight: usize,
    /// Nombre d'allers-retours de transfert.
    pub rounds: usize,
}

/// Poignee de main TLS 1.3 complete en memoire (sans socket), puis echange
/// d'un message applicatif dans chaque sens.
pub fn handshake(c: ClientConfig, s: ServerConfig) -> Result<Bilan, String> {
    let mut client = ClientConnection::new(Arc::new(c), ServerName::try_from("localhost").unwrap())
        .map_err(|e| format!("client: {e}"))?;
    let mut server = ServerConnection::new(Arc::new(s)).map_err(|e| format!("server: {e}"))?;
    let mut first_flight = 0;
    let mut rounds = 0;
    while client.is_handshaking() || server.is_handshaking() {
        rounds += 1;
        if rounds > 20 {
            return Err("boucle".into());
        }
        let mut buf = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut buf).unwrap();
        }
        if rounds == 1 {
            first_flight = buf.len();
        }
        let mut rd = &buf[..];
        while !rd.is_empty() {
            server.read_tls(&mut rd).unwrap();
        }
        if let Err(e) = server.process_new_packets() {
            // Envoyer l'alerte au client pour qu'il voie l'echec aussi.
            let mut a = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut a).unwrap();
            }
            let mut rd = &a[..];
            while !rd.is_empty() {
                let _ = client.read_tls(&mut rd);
            }
            let ce = client.process_new_packets().err();
            return Err(format!("serveur: {e} ; client: {ce:?}"));
        }
        let mut buf = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut buf).unwrap();
        }
        let mut rd = &buf[..];
        while !rd.is_empty() {
            client.read_tls(&mut rd).unwrap();
        }
        client.process_new_packets().map_err(|e| format!("client: {e}"))?;
    }
    // Donnees applicatives aller-retour : prouve que les deux cles derivees concordent.
    use std::io::{Read, Write};
    client.writer().write_all(b"ping").unwrap();
    let mut buf = Vec::new();
    while client.wants_write() {
        client.write_tls(&mut buf).unwrap();
    }
    let mut rd = &buf[..];
    while !rd.is_empty() {
        server.read_tls(&mut rd).unwrap();
    }
    server.process_new_packets().map_err(|e| format!("server data: {e}"))?;
    let mut got = [0u8; 4];
    server.reader().read_exact(&mut got).map_err(|e| format!("lecture: {e}"))?;
    if &got != b"ping" {
        return Err("donnees corrompues".into());
    }
    Ok(Bilan {
        client_group: client.negotiated_key_exchange_group().map(|g| g.name()),
        server_group: server.negotiated_key_exchange_group().map(|g| g.name()),
        first_flight,
        rounds,
    })
}

pub fn names(p: &CryptoProvider) -> Vec<NamedGroup> {
    p.kx_groups.iter().map(|g| g.name()).collect()
}
