//! Test strict de l'essai CI PQ0 : `pq_check --pq`.
//!
//! TLS 1.3 en memoire et QUIC (quinn, Retry impose comme dans l'accept_loop du
//! plan de controle), fournisseur aws-lc-rs limite a X25519MLKEM768 des deux cotes :
//! - client PQ -> serveur PQ : X25519MLKEM768 negocie des deux cotes (TLS), connexion
//!   et message applicatif recus (QUIC, seul groupe offert par les deux pairs) ;
//! - client X25519 seul (aws-lc-rs, puis ring) -> serveur PQ : refuse avec
//!   NoKxGroupsInCommon, en TLS et en QUIC.
//!
//! Code de sortie : 0 si tout est conforme, 1 sinon, 2 sans `--pq`.
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pq0_essai::*;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::crypto::{aws_lc_rs, ring, CryptoProvider};
use rustls::NamedGroup;

const ALPN: &[u8] = b"ciphera/1";
const MSG: &[u8] = b"hello pq";
// Large : l'aarch64 tourne sous qemu-user (emulation).
const DELAI: Duration = Duration::from_secs(30);
const REFUS: &str = "NoKxGroupsInCommon";

fn pq() -> Arc<CryptoProvider> {
    with_groups(aws_lc_rs::default_provider(), vec![aws_lc_rs::kx_group::X25519MLKEM768])
}
fn x25519_aws() -> Arc<CryptoProvider> {
    with_groups(aws_lc_rs::default_provider(), vec![aws_lc_rs::kx_group::X25519])
}
fn x25519_ring() -> Arc<CryptoProvider> {
    with_groups(ring::default_provider(), vec![ring::kx_group::X25519])
}

struct Controles {
    echecs: Vec<String>,
}

impl Controles {
    fn verifie(&mut self, nom: &str, ok: bool, detail: String) {
        if ok {
            println!("OK     {nom} : {detail}");
        } else {
            println!("ECHEC  {nom} : {detail}");
            self.echecs.push(nom.to_string());
        }
    }
}

/// Echec par absence de groupe commun (et non par delai ou autre erreur).
fn refus<T>(r: &Result<T, String>) -> bool {
    matches!(r, Err(e) if e.contains(REFUS))
}

/// Issue d'une tentative de connexion QUIC.
struct Quic {
    client: Result<(), String>,
    serveur: Result<Vec<u8>, String>,
    retries: usize,
}

async fn quic(client_p: Arc<CryptoProvider>, server_p: Arc<CryptoProvider>, id: &Ident) -> Quic {
    let mut sc = server_cfg(server_p, id);
    sc.alpn_protocols = vec![ALPN.to_vec()];
    let qsc = QuicServerConfig::try_from(sc).expect("QuicServerConfig");
    let server_config = quinn::ServerConfig::with_crypto(Arc::new(qsc));
    let server = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).expect("endpoint serveur");
    let srv_addr: SocketAddr = server.local_addr().expect("adresse serveur");
    let retries = Arc::new(AtomicUsize::new(0));
    let srv = {
        let server = server.clone();
        let retries = retries.clone();
        tokio::spawn(async move {
            // Meme logique que l'accept_loop de Ciphera : Retry tant que
            // l'adresse n'est pas validee.
            while let Some(incoming) = server.accept().await {
                if !incoming.remote_address_validated() {
                    retries.fetch_add(1, Ordering::SeqCst);
                    if let Err(e) = incoming.retry() {
                        e.into_incoming().ignore();
                    }
                    continue;
                }
                let conn = incoming.await.map_err(|e| format!("serveur : poignee de main refusee : {e}"))?;
                let mut s = conn.accept_uni().await.map_err(|e| format!("serveur : flux : {e}"))?;
                return s.read_to_end(64).await.map_err(|e| format!("serveur : lecture : {e}"));
            }
            Err("serveur : point de terminaison ferme".to_string())
        })
    };

    let mut cc = client_cfg(client_p, id);
    cc.alpn_protocols = vec![ALPN.to_vec()];
    let qcc = QuicClientConfig::try_from(cc).expect("QuicClientConfig");
    let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("endpoint client");
    client.set_default_client_config(quinn::ClientConfig::new(Arc::new(qcc)));

    let conn = match tokio::time::timeout(DELAI, async {
        let conn = client
            .connect(srv_addr, "localhost")
            .map_err(|e| format!("client : {e}"))?
            .await
            .map_err(|e| format!("client : {e}"))?;
        let mut s = conn.open_uni().await.map_err(|e| format!("client : flux : {e}"))?;
        s.write_all(MSG).await.map_err(|e| format!("client : ecriture : {e}"))?;
        s.finish().map_err(|e| format!("client : fin de flux : {e}"))?;
        Ok::<quinn::Connection, String>(conn)
    })
    .await
    {
        Ok(r) => r,
        Err(_) => Err("client : delai depasse".to_string()),
    };
    let serveur = match tokio::time::timeout(DELAI, srv).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(format!("serveur : tache : {e}")),
        Err(_) => Err("serveur : delai depasse".to_string()),
    };
    if let Ok(c) = &conn {
        c.close(0u32.into(), b"fin");
    }
    server.close(0u32.into(), b"");
    client.close(0u32.into(), b"");
    let _ = tokio::time::timeout(Duration::from_secs(5), client.wait_idle()).await;
    Quic {
        client: conn.map(|_| ()),
        serveur,
        retries: retries.load(Ordering::SeqCst),
    }
}

#[tokio::main]
async fn main() {
    if !std::env::args().any(|a| a == "--pq") {
        eprintln!("usage : pq_check --pq");
        std::process::exit(2);
    }
    let id = ident();
    let mut b = Controles { echecs: Vec::new() };
    let x = Some(NamedGroup::X25519MLKEM768);

    // Le fournisseur « PQ seul » n'offre bien que X25519MLKEM768.
    let groupes = names(&pq());
    b.verifie(
        "fournisseur PQ = [X25519MLKEM768]",
        groupes == vec![NamedGroup::X25519MLKEM768],
        format!("{groupes:?}"),
    );

    // --- TLS 1.3 en memoire
    let r = handshake(client_cfg(pq(), &id), server_cfg(pq(), &id));
    let ok = matches!(&r, Ok(v) if v.client_group == x && v.server_group == x);
    b.verifie("TLS  client PQ -> serveur PQ : X25519MLKEM768 des deux cotes", ok, format!("{r:?}"));

    for (nom, p) in [
        ("TLS  client X25519 seul (aws-lc-rs) -> serveur PQ : refuse", x25519_aws()),
        ("TLS  client X25519 seul (ring) -> serveur PQ : refuse", x25519_ring()),
    ] {
        let r = handshake(client_cfg(p, &id), server_cfg(pq(), &id));
        let ok = matches!(&r, Err(e) if e.contains(REFUS));
        b.verifie(nom, ok, format!("{r:?}"));
    }

    // --- QUIC (quinn), Retry impose
    let q = quic(pq(), pq(), &id).await;
    let ok = q.client.is_ok() && matches!(&q.serveur, Ok(v) if v == MSG) && q.retries >= 1;
    b.verifie(
        "QUIC client PQ -> serveur PQ (Retry) : connecte, message recu",
        ok,
        format!("client {:?} ; serveur {:?} ; Retry {}", q.client, q.serveur.as_ref().map(|v| String::from_utf8_lossy(v).into_owned()), q.retries),
    );

    for (nom, p) in [
        ("QUIC client X25519 seul (aws-lc-rs) -> serveur PQ : refuse", x25519_aws()),
        ("QUIC client X25519 seul (ring) -> serveur PQ : refuse", x25519_ring()),
    ] {
        let q = quic(p, pq(), &id).await;
        let ok = q.client.is_err() && q.serveur.is_err() && (refus(&q.client) || refus(&q.serveur));
        b.verifie(nom, ok, format!("client {:?} ; serveur {:?}", q.client, q.serveur.map(|v| v.len())));
    }

    if b.echecs.is_empty() {
        println!("RESULTAT : OK (X25519MLKEM768 negocie, X25519 seul refuse, TLS et QUIC)");
    } else {
        println!("RESULTAT : ECHEC ({} controle(s)) : {:?}", b.echecs.len(), b.echecs);
        std::process::exit(1);
    }
}
