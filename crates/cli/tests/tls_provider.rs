//! `ciphera-cli` n'a aucune pile TLS : l'updater telecharge par `curl` et
//! verifie minisign + SHA-256. Rien a installer, donc pas d'aws-lc-rs lie
//! dans ce binaire. Si une crate TLS entre dans ses dependances, ce test
//! echoue : activer alors la feature `tls` de `shared` et appeler
//! `shared::tls::install()` en tete de `main` (comme les autres binaires,
//! avec leur test `tls_provider`).

#[test]
fn cli_has_no_tls_stack() {
    let manifest = include_str!("../Cargo.toml");
    let tls = [
        "rustls",
        "reqwest",
        "hyper-tls",
        "quinn",
        "lettre",
        "ureq",
        "native-tls",
        "openssl",
        "instant-acme",
        "aws-lc",
        "ring",
        "\"tls\"",
    ];
    let found: Vec<&str> = tls
        .into_iter()
        .filter(|name| manifest.contains(name))
        .collect();
    assert!(
        found.is_empty(),
        "ciphera-cli depend de {found:?} : installer shared::tls en tete de main"
    );
}
