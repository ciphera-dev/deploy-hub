//! Voie A, question 1(b) : rustls + aws-lc-rs, X25519MLKEM768 seul des deux cotes.
use pq0_essai::*;
use rustls::crypto::{aws_lc_rs, ring};

fn main() {
    let id = ident();
    let aws = aws_lc_rs::default_provider();
    println!("aws-lc-rs DEFAULT_KX_GROUPS = {:?}", names(&aws));
    println!("aws-lc-rs ALL_KX_GROUPS     = {:?}", aws_lc_rs::ALL_KX_GROUPS.iter().map(|g| g.name()).collect::<Vec<_>>());
    println!("ring      DEFAULT_KX_GROUPS = {:?}", names(&ring::default_provider()));

    let pq = || with_groups(aws_lc_rs::default_provider(), vec![aws_lc_rs::kx_group::X25519MLKEM768]);
    let x25519_aws = || with_groups(aws_lc_rs::default_provider(), vec![aws_lc_rs::kx_group::X25519]);
    let x25519_ring = || with_groups(ring::default_provider(), vec![ring::kx_group::X25519]);

    println!("\n[1] client PQ seul (aws-lc-rs) -> serveur PQ seul (aws-lc-rs)");
    println!("    {:?}", handshake(client_cfg(pq(), &id), server_cfg(pq(), &id)));

    println!("\n[2] client X25519 seul (aws-lc-rs) -> serveur PQ seul : doit echouer");
    println!("    {:?}", handshake(client_cfg(x25519_aws(), &id), server_cfg(pq(), &id)));

    println!("\n[3] client X25519 seul (ring, = Ciphera aujourd'hui) -> serveur PQ seul : doit echouer");
    println!("    {:?}", handshake(client_cfg(x25519_ring(), &id), server_cfg(pq(), &id)));

    println!("\n[4] client aws-lc-rs par defaut (rustls sans prefer-post-quantum) -> serveur PQ seul");
    let def = std::sync::Arc::new(aws_lc_rs::default_provider());
    println!("    {:?}", handshake(client_cfg(def.clone(), &id), server_cfg(pq(), &id)));

    println!("\n[5] client ring (X25519,P-256,P-384) -> serveur aws-lc-rs par defaut (PQ dans la liste) : repli X25519");
    println!("    {:?}", handshake(client_cfg(std::sync::Arc::new(ring::default_provider()), &id), server_cfg(def.clone(), &id)));

    println!("\n[6] client PQ seul -> serveur aws-lc-rs par defaut");
    println!("    {:?}", handshake(client_cfg(pq(), &id), server_cfg(def, &id)));
}
