//! Voie A, question 1(c) : quinn 0.11.12 (feature rustls-ring, comme Ciphera) avec
//! une configuration rustls aws-lc-rs limitee a X25519MLKEM768, Retry impose comme
//! dans crates/control-plane/src/agents/transport.rs (accept_loop). Un relais UDP
//! entre client et serveur journalise la taille de chaque datagramme.
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pq0_essai::*;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::crypto::{aws_lc_rs, ring, CryptoProvider};
use tokio::net::UdpSocket;

type Log = Arc<Mutex<Vec<(&'static str, usize)>>>;

/// Relais UDP : client <-> relais <-> serveur. Renvoie l'adresse a viser.
async fn relay(server: SocketAddr, log: Log) -> SocketAddr {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    back.connect(server).await.unwrap();
    let addr = front.local_addr().unwrap();
    let client: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    {
        let (front, back, client, log) = (front.clone(), back.clone(), client.clone(), log.clone());
        tokio::spawn(async move {
            let mut b = vec![0u8; 65536];
            loop {
                let (n, from) = front.recv_from(&mut b).await.unwrap();
                *client.lock().unwrap() = Some(from);
                log.lock().unwrap().push(("C->S", n));
                back.send(&b[..n]).await.unwrap();
            }
        });
    }
    tokio::spawn(async move {
        let mut b = vec![0u8; 65536];
        loop {
            let n = back.recv(&mut b).await.unwrap();
            log.lock().unwrap().push(("S->C", n));
            let to = *client.lock().unwrap();
            if let Some(to) = to {
                front.send_to(&b[..n], to).await.unwrap();
            }
        }
    });
    addr
}

async fn essai(nom: &str, client_p: Arc<CryptoProvider>, server_p: Arc<CryptoProvider>, id: &Ident) {
    println!("\n== {nom}");
    let mut sc = server_cfg(server_p, id);
    sc.alpn_protocols = vec![b"ciphera/1".to_vec()];
    let qsc = QuicServerConfig::try_from(sc).unwrap();
    let server_config = quinn::ServerConfig::with_crypto(Arc::new(qsc));
    let server = quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
    let retries = Arc::new(AtomicUsize::new(0));
    let srv_addr = server.local_addr().unwrap();
    let srv_task = {
        let server = server.clone();
        let retries = retries.clone();
        tokio::spawn(async move {
            while let Some(incoming) = server.accept().await {
                if !incoming.remote_address_validated() {
                    retries.fetch_add(1, Ordering::SeqCst);
                    if let Err(e) = incoming.retry() {
                        e.into_incoming().ignore();
                    }
                    continue;
                }
                match incoming.await {
                    Ok(conn) => {
                        println!("   serveur : connexion acceptee de {}", conn.remote_address());
                        if let Ok(mut s) = conn.accept_uni().await {
                            let v = s.read_to_end(64).await.unwrap_or_default();
                            println!("   serveur : recu {:?}", String::from_utf8_lossy(&v));
                        }
                        return;
                    }
                    Err(e) => {
                        println!("   serveur : poignee de main refusee : {e}");
                        return;
                    }
                }
            }
        })
    };
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let via = relay(srv_addr, log.clone()).await;

    let mut cc = client_cfg(client_p, id);
    cc.alpn_protocols = vec![b"ciphera/1".to_vec()];
    let qcc = QuicClientConfig::try_from(cc).unwrap();
    let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    client.set_default_client_config(quinn::ClientConfig::new(Arc::new(qcc)));
    let res = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        client.connect(via, "localhost").unwrap().await
    })
    .await;
    match res {
        Ok(Ok(conn)) => {
            println!("   client : connecte (rtt {:?})", conn.rtt());
            let mut s = conn.open_uni().await.unwrap();
            s.write_all(b"hello pq").await.unwrap();
            s.finish().unwrap();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), srv_task).await;
            conn.close(0u32.into(), b"fin");
        }
        Ok(Err(e)) => println!("   client : echec : {e}"),
        Err(_) => println!("   client : delai depasse"),
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    println!("   Retry emis par le serveur : {}", retries.load(Ordering::SeqCst));
    let l = log.lock().unwrap();
    let premiers: Vec<_> = l.iter().take(10).collect();
    println!("   datagrammes (sens, octets), 10 premiers : {premiers:?}");
    server.close(0u32.into(), b"");
    client.wait_idle().await;
}

#[tokio::main]
async fn main() {
    let id = ident();
    let pq = || with_groups(aws_lc_rs::default_provider(), vec![aws_lc_rs::kx_group::X25519MLKEM768]);
    let x_ring = || with_groups(ring::default_provider(), vec![ring::kx_group::X25519]);
    essai("QUIC : client PQ seul -> serveur PQ seul (Retry impose)", pq(), pq(), &id).await;
    essai("QUIC : client X25519 seul (ring) -> serveur PQ seul (Retry impose) : doit echouer", x_ring(), pq(), &id).await;
    essai("QUIC temoin : X25519 (ring) des deux cotes (Ciphera aujourd'hui)", x_ring(), x_ring(), &id).await;
    // Voie B sur QUIC : client maison -> serveur aws-lc-rs.
    let b = with_groups(ring::default_provider(), vec![pq0_essai::hybride::X25519MLKEM768_MAISON]);
    essai("QUIC : client voie B (ring + libcrux) -> serveur voie A PQ seul", b.clone(), pq(), &id).await;
    essai("QUIC : client voie A PQ seul -> serveur voie B (ring + libcrux)", pq(), b, &id).await;
}
