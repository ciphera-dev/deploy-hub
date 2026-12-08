//! Fournisseur cryptographique rustls commun : aws-lc-rs (decision D1), avec
//! l'echange de cles hybride post-quantique X25519MLKEM768 en tete.
//!
//! - [`provider`] : X25519MLKEM768, puis X25519, P-256 et P-384. Un pair
//!   capable de PQ le negocie des le premier vol ; un pair classique se
//!   replie sur X25519 sans aller-retour de plus (le serveur suit l'ordre du
//!   client, et le client annonce d'abord une part X25519MLKEM768).
//! - [`pq_only_provider`] : X25519MLKEM768 seul. Variante du lien des agents
//!   (QUIC + mTLS, PQ2), ou les deux bouts sont a nous : un pair classique y
//!   est refuse (`NoKxGroupsInCommon`) au lieu de negocier X25519.
//! - [`install`] : a appeler en tete de chaque `main` (plan de controle,
//!   agent, proxy), avant tout usage de TLS. Les crates qui prennent le
//!   fournisseur par defaut du processus (axum-server pour le panneau,
//!   Pingora, instant-acme, lettre) recoivent alors celui-ci. Sans cela,
//!   rustls panique des que ses deux features `ring` et `aws_lc_rs` sont
//!   actives (pingora-rustls impose `ring`), et Pingora installerait ring,
//!   sans groupe post-quantique.

use std::fmt;

use rustls::NamedGroup;
use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::crypto::{CryptoProvider, SupportedKxGroup};

/// Groupes d'echange de cles de [`provider`], par ordre de preference.
const GROUPS: [&dyn SupportedKxGroup; 4] = [
    kx_group::X25519MLKEM768,
    kx_group::X25519,
    kx_group::SECP256R1,
    kx_group::SECP384R1,
];

/// Fournisseur commun : suites et signatures par defaut d'aws-lc-rs,
/// groupes [X25519MLKEM768, X25519, P-256, P-384].
pub fn provider() -> CryptoProvider {
    CryptoProvider {
        kx_groups: GROUPS.to_vec(),
        ..aws_lc_rs::default_provider()
    }
}

/// Variante « PQ seul » : X25519MLKEM768 et rien d'autre (TLS 1.3 seulement,
/// le groupe n'existe pas en TLS 1.2). Reservee aux liens dont les deux bouts
/// sont des binaires Ciphera.
pub fn pq_only_provider() -> CryptoProvider {
    CryptoProvider {
        kx_groups: vec![kx_group::X25519MLKEM768],
        ..aws_lc_rs::default_provider()
    }
}

/// Un autre fournisseur etait deja installe par defaut dans le processus
/// (installation trop tardive : Pingora installe ring s'il passe le premier).
#[derive(Debug)]
pub struct ForeignProvider {
    groups: Vec<NamedGroup>,
}

impl fmt::Display for ForeignProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "fournisseur TLS par defaut deja installe avec les groupes {:?} \
             (attendu : X25519MLKEM768 en tete, shared::tls::install au debut de main)",
            self.groups
        )
    }
}

impl std::error::Error for ForeignProvider {}

/// Installe [`provider`] comme fournisseur par defaut du processus.
/// Idempotent ; erreur si un autre fournisseur l'a precede (le premier
/// installe reste, rustls ne permet pas de le remplacer).
pub fn install() -> Result<(), ForeignProvider> {
    // Refus si deja installe : le controle ci-dessous dit par qui.
    let _ = CryptoProvider::install_default(provider());
    let groups = CryptoProvider::get_default()
        .map(|p| names(&p.kx_groups))
        .unwrap_or_default();
    if groups == names(&GROUPS) {
        Ok(())
    } else {
        Err(ForeignProvider { groups })
    }
}

fn names(groups: &[&dyn SupportedKxGroup]) -> Vec<NamedGroup> {
    groups.iter().map(|g| g.name()).collect()
}

/// Appel attendu en tete de chaque `fn main` des binaires.
pub const MAIN_INSTALL: &str = "if let Err(e) = shared::tls::install()";

/// Pour le test de chaque binaire (`tests/tls_provider.rs`) : chaque
/// `fn main` du niveau du fichier (ligne sans indentation, `async` permis)
/// commence par [`MAIN_INSTALL`] (commentaires permis avant). Un `main` qui
/// l'oublie fait echouer le test. Les `pub fn main` de modules, appeles par
/// le vrai `main`, ne sont pas des points d'entree.
#[doc(hidden)]
pub fn check_main_source(src: &str) -> Result<(), String> {
    let mut mains = 0;
    let starts = src.match_indices('\n').map(|(i, _)| i + 1);
    for start in std::iter::once(0).chain(starts) {
        let line = &src[start..];
        if !(line.starts_with("fn main()") || line.starts_with("async fn main()")) {
            continue;
        }
        mains += 1;
        let body = line
            .find('{')
            .map(|open| &line[open + 1..])
            .ok_or("fn main sans corps")?;
        // Premiere ligne de code du corps (lignes vides et commentaires sautes).
        let first = body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("//"))
            .unwrap_or("");
        if !first.starts_with(MAIN_INSTALL) {
            return Err(format!(
                "fn main n{mains} : premiere instruction `{first}`, attendu `{MAIN_INSTALL}`"
            ));
        }
    }
    if mains == 0 {
        return Err("aucun fn main".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group_names(p: &CryptoProvider) -> Vec<NamedGroup> {
        names(&p.kx_groups)
    }

    #[test]
    fn hybrid_group_comes_first_then_classical_ones() {
        assert_eq!(
            group_names(&provider()),
            [
                NamedGroup::X25519MLKEM768,
                NamedGroup::X25519,
                NamedGroup::secp256r1,
                NamedGroup::secp384r1,
            ]
        );
    }

    #[test]
    fn pq_only_variant_offers_the_hybrid_group_alone() {
        assert_eq!(
            group_names(&pq_only_provider()),
            [NamedGroup::X25519MLKEM768]
        );
    }

    /// Ce que fait chaque `main` : installation, deuxieme appel sans effet,
    /// puis les constructeurs de configuration sans fournisseur explicite
    /// prennent le fournisseur commun.
    #[test]
    fn install_sets_the_process_default_and_is_idempotent() {
        install().unwrap();
        install().unwrap();
        let default = CryptoProvider::get_default().expect("fournisseur par defaut");
        assert_eq!(group_names(default), group_names(&provider()));
        let client = rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        assert_eq!(
            client.crypto_provider().kx_groups[0].name(),
            NamedGroup::X25519MLKEM768
        );
    }

    #[test]
    fn main_source_check_accepts_install_first() {
        let src = "use x;\n\n#[tokio::main]\nasync fn main() {\n    // Fournisseur.\n    \
                   if let Err(e) = shared::tls::install() {\n        exit(e);\n    }\n    run();\n}\n";
        assert_eq!(check_main_source(src), Ok(()));
    }

    #[test]
    fn main_source_check_rejects_a_main_without_install() {
        let src = "fn main() {\n    run();\n    if let Err(e) = shared::tls::install() {}\n}\n";
        assert!(check_main_source(src).is_err());
    }

    #[test]
    fn main_source_check_rejects_one_forgotten_main_among_two() {
        let src = "#[cfg(unix)]\nfn main() {\n    if let Err(e) = shared::tls::install() {}\n}\n\
                   #[cfg(not(unix))]\nfn main() {\n    exit(1);\n}\n";
        assert!(check_main_source(src).is_err());
    }

    /// Seuls les `fn main` du niveau du fichier sont des points d'entree ;
    /// un `pub fn main` de module (appele par le vrai `main`) n'en est pas un.
    #[test]
    fn main_source_check_ignores_a_module_main() {
        let src = "fn main() {\n    if let Err(e) = shared::tls::install() {}\n    unix::main();\n}\n\
                   mod unix {\n    pub fn main() {\n        run();\n    }\n}\n";
        assert_eq!(check_main_source(src), Ok(()));
    }

    #[test]
    fn main_source_check_rejects_a_source_without_main() {
        assert!(check_main_source("fn run() {}\n").is_err());
    }
}
