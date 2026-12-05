//! Voie B, question 3 : groupe X25519MLKEM768 maison (ring + libcrux-ml-kem)
//! contre la reference aws-lc-rs de rustls, dans les deux sens.
use pq0_essai::hybride::X25519MLKEM768_MAISON;
use pq0_essai::*;
use rustls::crypto::{aws_lc_rs, ring};

fn main() {
    let id = ident();
    // Fournisseur voie B : ring entier (suites, signatures) + groupe maison seul.
    let b = || with_groups(ring::default_provider(), vec![X25519MLKEM768_MAISON]);
    // Variante realiste voie B : maison en tete puis X25519/P-256/P-384 de ring.
    let b_large = || {
        with_groups(
            ring::default_provider(),
            vec![X25519MLKEM768_MAISON, ring::kx_group::X25519, ring::kx_group::SECP256R1, ring::kx_group::SECP384R1],
        )
    };
    let a = || with_groups(aws_lc_rs::default_provider(), vec![aws_lc_rs::kx_group::X25519MLKEM768]);

    let cas: Vec<(&str, _, _)> = vec![
        ("client B -> serveur A (PQ seul des deux cotes)", client_cfg(b(), &id), server_cfg(a(), &id)),
        ("client A -> serveur B (PQ seul des deux cotes)", client_cfg(a(), &id), server_cfg(b(), &id)),
        ("client B -> serveur B", client_cfg(b(), &id), server_cfg(b(), &id)),
        ("client ring X25519 -> serveur B PQ seul (doit echouer)",
            client_cfg(with_groups(ring::default_provider(), vec![ring::kx_group::X25519]), &id), server_cfg(b(), &id)),
        ("client ring par defaut -> serveur B large (repli X25519)",
            client_cfg(std::sync::Arc::new(ring::default_provider()), &id), server_cfg(b_large(), &id)),
        ("client A par defaut aws-lc-rs -> serveur B large",
            client_cfg(std::sync::Arc::new(aws_lc_rs::default_provider()), &id), server_cfg(b_large(), &id)),
    ];
    let mut ok = 0;
    for (nom, c, s) in cas {
        println!("{nom}\n    {:?}", handshake(c, s));
        ok += 1;
    }
    // Repetition pour attraper un defaut intermittent (rejet implicite, aleas).
    let mut reussites = 0;
    for i in 0..500 {
        let (c, s) = if i % 2 == 0 {
            (client_cfg(b(), &id), server_cfg(a(), &id))
        } else {
            (client_cfg(a(), &id), server_cfg(b(), &id))
        };
        if let Ok(r) = handshake(c, s) {
            if r.client_group == Some(rustls::NamedGroup::X25519MLKEM768) {
                reussites += 1;
            }
        }
    }
    println!("\n{ok} cas affiches ; repetition A<->B : {reussites}/500 poignees de main X25519MLKEM768 reussies");
}
