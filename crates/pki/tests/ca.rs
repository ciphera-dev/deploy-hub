//! Tests de l'autorite de certification d'instance.

use pki::Ca;
use rcgen::{KeyPair, PublicKeyData};
use shared::ids::ServerId;
use x509_parser::prelude::*;

fn parse_pem(pem: &str) -> Vec<u8> {
    x509_parser::pem::parse_x509_pem(pem.as_bytes())
        .expect("PEM valide")
        .1
        .contents
}

#[test]
fn agent_cert_chains_to_ca() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let agent_key = KeyPair::generate().unwrap();
    let id = ServerId::new();
    let bundle = ca
        .issue_agent_cert(id, &agent_key.subject_public_key_info())
        .unwrap();
    assert!(bundle.key_pem.is_none(), "la cle de l'agent reste chez lui");

    let ca_der = parse_pem(ca.cert_pem());
    let agent_der = parse_pem(&bundle.cert_pem);
    let (_, ca_cert) = X509Certificate::from_der(&ca_der).unwrap();
    let (_, agent_cert) = X509Certificate::from_der(&agent_der).unwrap();

    assert_eq!(agent_cert.issuer(), ca_cert.subject());
    agent_cert
        .verify_signature(Some(ca_cert.public_key()))
        .expect("signature de l'agent verifiee par la CA");
    assert!(ca_cert.is_ca());
    assert!(!agent_cert.is_ca());
    // Le certificat porte bien la cle publique fournie, et l'identifiant.
    assert_eq!(
        agent_cert.public_key().raw,
        agent_key.subject_public_key_info().as_slice()
    );
    let cn = agent_cert
        .subject()
        .iter_common_name()
        .next()
        .unwrap()
        .as_str()
        .unwrap();
    assert_eq!(cn, id.to_string());
    assert_eq!(
        bundle.fingerprint_sha256,
        pki::fingerprint_sha256(&agent_der)
    );
}

#[test]
fn other_ca_does_not_verify_agent_cert() {
    let ca = Ca::generate("CA A").unwrap();
    let other = Ca::generate("CA B").unwrap();
    let agent_key = KeyPair::generate().unwrap();
    let bundle = ca
        .issue_agent_cert(ServerId::new(), &agent_key.subject_public_key_info())
        .unwrap();
    let agent_der = parse_pem(&bundle.cert_pem);
    let other_der = parse_pem(other.cert_pem());
    let (_, agent_cert) = X509Certificate::from_der(&agent_der).unwrap();
    let (_, other_cert) = X509Certificate::from_der(&other_der).unwrap();
    assert!(
        agent_cert
            .verify_signature(Some(other_cert.public_key()))
            .is_err()
    );
}

#[test]
fn server_cert_has_requested_sans_and_chains_to_ca() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let bundle = ca
        .issue_server_cert(&["203.0.113.7".to_string(), "localhost".to_string()])
        .unwrap();
    assert!(bundle.key_pem.as_deref().unwrap().contains("PRIVATE KEY"));
    let der = parse_pem(&bundle.cert_pem);
    let (_, cert) = X509Certificate::from_der(&der).unwrap();
    let ca_der = parse_pem(ca.cert_pem());
    let (_, ca_cert) = X509Certificate::from_der(&ca_der).unwrap();
    cert.verify_signature(Some(ca_cert.public_key())).unwrap();
    let sans = cert.subject_alternative_name().unwrap().unwrap();
    let names = &sans.value.general_names;
    assert!(
        names
            .iter()
            .any(|n| matches!(n, GeneralName::IPAddress(ip) if *ip == [203, 0, 113, 7]))
    );
    assert!(
        names
            .iter()
            .any(|n| matches!(n, GeneralName::DNSName("localhost")))
    );
    // Format de l'empreinte : 32 octets, majuscules, separes par ':'.
    let fp = &bundle.fingerprint_sha256;
    assert_eq!(fp.len(), 32 * 3 - 1);
    assert!(fp.split(':').all(|p| {
        p.len() == 2
            && p.chars()
                .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))
    }));
    assert_eq!(*fp, pki::fingerprint_sha256(&der));
}

#[test]
fn reissuing_for_the_same_key_gives_distinct_serials() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let key = KeyPair::generate().unwrap();
    let spki = key.subject_public_key_info();
    let id = ServerId::new();
    let serial = |pem: &str| {
        let der = parse_pem(pem);
        let (_, c) = X509Certificate::from_der(&der).unwrap();
        c.raw_serial().to_vec()
    };
    let a = serial(&ca.issue_agent_cert(id, &spki).unwrap().cert_pem);
    let b = serial(&ca.issue_agent_cert(id, &spki).unwrap().cert_pem);
    assert_ne!(a, b);
    assert!(a.len() <= 16 && a[0] & 0x80 == 0, "{a:?}");
    let s1 = serial(
        &ca.issue_server_cert(&["localhost".into()])
            .unwrap()
            .cert_pem,
    );
    let s2 = serial(
        &ca.issue_server_cert(&["localhost".into()])
            .unwrap()
            .cert_pem,
    );
    assert_ne!(s1, s2);
}

#[test]
fn agent_key_is_generated_on_the_agent_side() {
    let key = pki::AgentKey::generate().unwrap();
    // La CA ne recoit que la cle publique.
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let id = ServerId::new();
    let bundle = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    let der = parse_pem(&bundle.cert_pem);
    let (_, cert) = X509Certificate::from_der(&der).unwrap();
    assert_eq!(cert.public_key().raw, key.public_key_der());
    // La cle privee PEM correspond a cette cle publique.
    let reloaded = KeyPair::from_pem(key.key_pem()).unwrap();
    assert_eq!(
        reloaded.subject_public_key_info().as_slice(),
        key.public_key_der()
    );
    assert!(!format!("{key:?}").contains("PRIVATE"));
}

#[test]
fn agent_id_is_read_back_from_the_san() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let key = pki::AgentKey::generate().unwrap();
    let id = ServerId::new();
    let bundle = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    let der = parse_pem(&bundle.cert_pem);
    assert_eq!(pki::agent_id_from_cert(&der), Some(id));
    // Un certificat serveur n'a pas de SAN d'agent.
    let server = ca.issue_server_cert(&["localhost".into()]).unwrap();
    assert_eq!(pki::agent_id_from_cert(&parse_pem(&server.cert_pem)), None);
    assert_eq!(pki::agent_id_from_cert(b"pas un certificat"), None);
}

#[test]
fn server_cert_ip_is_read_back_from_pem() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let bundle = ca
        .issue_server_cert(&["203.0.113.9".to_string(), "localhost".to_string()])
        .unwrap();
    assert_eq!(
        pki::ip_from_cert_pem(&bundle.cert_pem),
        Some("203.0.113.9".parse().unwrap())
    );
}

#[test]
fn cert_without_single_ip_san_gives_none() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let names = ca
        .issue_server_cert(&["panel.example.com".to_string()])
        .unwrap();
    assert_eq!(pki::ip_from_cert_pem(&names.cert_pem), None);
    let two = ca
        .issue_server_cert(&["203.0.113.9".to_string(), "2001:db8::9".to_string()])
        .unwrap();
    assert_eq!(pki::ip_from_cert_pem(&two.cert_pem), None);
    assert_eq!(pki::ip_from_cert_pem("pas un certificat"), None);
}

/// CA rechargee depuis ses fichiers PEM : les certificats renouveles
/// chainent toujours a la meme CA, l'agent garde sa cle et son identifiant.
#[test]
fn reloaded_ca_renews_agent_and_server_certs() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let loaded = Ca::load(ca.cert_pem(), &ca.key_pem()).unwrap();
    let agent_key = KeyPair::generate().unwrap();
    let id = ServerId::new();
    let old = ca
        .issue_agent_cert(id, &agent_key.subject_public_key_info())
        .unwrap();
    let old_der = parse_pem(&old.cert_pem);
    let new = loaded.renew_agent_cert(&old_der).unwrap();
    assert_ne!(new.fingerprint_sha256, old.fingerprint_sha256);
    let new_der = parse_pem(&new.cert_pem);
    assert_eq!(pki::agent_id_from_cert(&new_der), Some(id));
    assert_eq!(
        pki::public_key_der(&new_der).unwrap(),
        agent_key.subject_public_key_info()
    );
    let ca_der = parse_pem(ca.cert_pem());
    let (_, ca_cert) = X509Certificate::from_der(&ca_der).unwrap();
    let (_, renewed) = X509Certificate::from_der(&new_der).unwrap();
    renewed
        .verify_signature(Some(ca_cert.public_key()))
        .expect("signe par la meme CA");
    assert_eq!(renewed.issuer(), ca_cert.subject());

    let link = ca
        .issue_server_cert(&["203.0.113.7".into(), "localhost".into()])
        .unwrap();
    let again = loaded.renew_server_cert(&link.cert_pem).unwrap();
    assert!(again.key_pem.is_some(), "nouvelle cle");
    let srv_der = parse_pem(&again.cert_pem);
    let (_, srv) = X509Certificate::from_der(&srv_der).unwrap();
    srv.verify_signature(Some(ca_cert.public_key())).unwrap();
    assert_eq!(
        pki::ips_from_cert_pem(&again.cert_pem),
        vec!["203.0.113.7".parse::<std::net::IpAddr>().unwrap()]
    );
    let names: Vec<String> = srv
        .subject_alternative_name()
        .unwrap()
        .unwrap()
        .value
        .general_names
        .iter()
        .filter_map(|n| match n {
            GeneralName::DNSName(d) => Some((*d).to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["localhost".to_string()]);
}

/// Simulation du temps : un certificat d'agent (365 j) est a renouveler a
/// partir des deux tiers de sa validite, et bien sur une fois expire.
#[test]
fn renewal_is_due_after_two_thirds_of_the_validity() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let key = KeyPair::generate().unwrap();
    let cert = ca
        .issue_agent_cert(ServerId::new(), &key.subject_public_key_info())
        .unwrap();
    let der = parse_pem(&cert.cert_pem);
    let (from, to) = pki::validity_unix(&der).unwrap();
    let day = 86_400;
    // Debut un jour avant l'emission (decalage d'horloge tolere).
    assert_eq!(to - from, 366 * day);
    let now = from + day;
    assert_eq!(pki::renewal_due(&der, now), Some(false));
    assert_eq!(pki::renewal_due(&der, now + 200 * day), Some(false));
    assert_eq!(pki::renewal_due(&der, now + 244 * day), Some(true));
    assert_eq!(pki::renewal_due(&der, to + day), Some(true), "expire");
    assert_eq!(pki::renewal_due(b"pas un certificat", now), None);
}

/// Certificats feuilles (agent et serveur) : extension BasicConstraints
/// presente, CA:false, critique.
#[test]
fn leaf_has_ca_false() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let agent_key = KeyPair::generate().unwrap();
    let agent = ca
        .issue_agent_cert(ServerId::new(), &agent_key.subject_public_key_info())
        .unwrap();
    let server = ca.issue_server_cert(&["localhost".into()]).unwrap();
    for pem in [&agent.cert_pem, &server.cert_pem] {
        let der = parse_pem(pem);
        let (_, cert) = X509Certificate::from_der(&der).unwrap();
        let bc = cert
            .basic_constraints()
            .unwrap()
            .expect("BasicConstraints explicite");
        assert!(!bc.value.ca, "CA:false");
        assert!(bc.critical, "extension critique");
    }
}

/// `issued_by` : signature de la CA verifiee (dates ignorees : un
/// certificat expire reste reconnu), autre CA ou DER illisible refuses.
#[test]
fn issued_by_checks_the_ca_signature() {
    let ca = Ca::generate("CA A").unwrap();
    let other = Ca::generate("CA A").unwrap();
    let key = KeyPair::generate().unwrap();
    let id = ServerId::new();
    let now = 1_900_000_000;
    let expired = ca
        .issue_agent_cert_between(
            id,
            &key.subject_public_key_info(),
            now - 400 * 86_400,
            now - 35 * 86_400,
        )
        .unwrap();
    let der = parse_pem(&expired.cert_pem);
    let ca_der = parse_pem(ca.cert_pem());
    assert!(pki::issued_by(&ca_der, &der));
    // Meme nom de CA, autre cle : refuse.
    assert!(!pki::issued_by(&parse_pem(other.cert_pem()), &der));
    assert!(!pki::issued_by(b"pas une CA", &der));
    assert!(!pki::issued_by(&ca_der, b"pas un certificat"));
}

/// Certificat serveur re-signe (signataire root) : meme cle publique, memes
/// SAN, 730 jours, aucune cle generee ; signe par la CA.
#[test]
fn reissued_server_cert_keeps_the_key_and_the_names() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let mut link = ca
        .issue_server_cert(&["203.0.113.7".into(), "localhost".into()])
        .unwrap();
    let _ = link.key_pem.take();
    let old_der = parse_pem(&link.cert_pem);
    let again = ca.reissue_server_cert(&link.cert_pem).unwrap();
    assert!(again.key_pem.is_none(), "aucune nouvelle cle");
    let new_der = parse_pem(&again.cert_pem);
    assert_ne!(again.fingerprint_sha256, link.fingerprint_sha256);
    assert_eq!(
        pki::public_key_der(&new_der).unwrap(),
        pki::public_key_der(&old_der).unwrap(),
        "meme cle"
    );
    assert!(pki::issued_by(&parse_pem(ca.cert_pem()), &new_der));
    assert_eq!(
        pki::ips_from_cert_pem(&again.cert_pem),
        vec!["203.0.113.7".parse::<std::net::IpAddr>().unwrap()]
    );
    let (from, to) = pki::validity_unix(&new_der).unwrap();
    assert_eq!(to - from, 731 * 86_400);
    // Certificat d'agent (sans SAN DNS ni IP) : refuse.
    let key = KeyPair::generate().unwrap();
    let agent = ca
        .issue_agent_cert(ServerId::new(), &key.subject_public_key_info())
        .unwrap();
    assert!(ca.reissue_server_cert(&agent.cert_pem).is_err());
}

/// CA chargee avec une cle qui ne correspond pas a son certificat : refusee.
#[test]
fn load_refuses_a_key_that_does_not_match_the_certificate() {
    let ca = Ca::generate("Ciphera test CA").unwrap();
    let other = Ca::generate("Ciphera test CA").unwrap();
    assert!(Ca::load(ca.cert_pem(), &other.key_pem()).is_err());
    assert!(Ca::load(ca.cert_pem(), &ca.key_pem()).is_ok());
}

/// Jeu de CA (rotation) : tous les certificats d'un PEM sont lus, dans
/// l'ordre ; un certificat est reconnu s'il est emis par l'une d'elles.
#[test]
fn a_ca_bundle_lists_every_certificate() {
    let current = Ca::generate("Ciphera CA").unwrap();
    let next = Ca::generate("Ciphera CA 2").unwrap();
    let bundle = format!("{}{}", current.cert_pem(), next.cert_pem());
    let ders = pki::ders_from_pem(&bundle);
    assert_eq!(
        ders,
        vec![parse_pem(current.cert_pem()), parse_pem(next.cert_pem())]
    );
    assert!(pki::ders_from_pem("pas un PEM").is_empty());
    let key = KeyPair::generate().unwrap();
    let issued = next
        .issue_agent_cert(ServerId::new(), &key.subject_public_key_info())
        .unwrap();
    let der = parse_pem(&issued.cert_pem);
    assert!(pki::issued_by_any(&ders, &der));
    assert!(!pki::issued_by_any(&ders[..1], &der));
    assert!(!pki::issued_by_any(&[], &der));
}

/// Une CA racine (signee par elle-meme, CA:true) est reconnue ; un
/// certificat d'agent ou serveur ne l'est pas.
#[test]
fn self_signed_ca_is_recognised() {
    let ca = Ca::generate("Ciphera CA").unwrap();
    assert!(pki::is_root_ca(&parse_pem(ca.cert_pem())));
    let mut server = ca.issue_server_cert(&["localhost".into()]).unwrap();
    let _ = server.key_pem.take();
    assert!(!pki::is_root_ca(&parse_pem(&server.cert_pem)));
    assert!(!pki::is_root_ca(b"pas un certificat"));
    assert_eq!(pki::sha256(b"abc").len(), 32);
    assert_ne!(pki::sha256(b"abc"), pki::sha256(b"abd"));
}

/// Identite d'un certificat serveur (cle publique et SAN) : inchangee par
/// une re-signature (autre CA, meme cle, memes SAN), changee par une autre
/// cle ou d'autres SAN.
#[test]
fn server_identity_survives_reissue_only() {
    let ca = Ca::generate("Ciphera CA").unwrap();
    let other = Ca::generate("Ciphera CA 2").unwrap();
    let sans = ["203.0.113.7".to_string(), "localhost".to_string()];
    let mut cert = ca.issue_server_cert(&sans).unwrap();
    let _ = cert.key_pem.take();
    let id = pki::server_identity(&cert.cert_pem).expect("identite");
    let reissued = other.reissue_server_cert(&cert.cert_pem).unwrap();
    assert_eq!(pki::server_identity(&reissued.cert_pem), Some(id.clone()));
    let mut new_key = ca.issue_server_cert(&sans).unwrap();
    let _ = new_key.key_pem.take();
    assert_ne!(pki::server_identity(&new_key.cert_pem), Some(id.clone()));
    let mut new_sans = ca.issue_server_cert(&["localhost".into()]).unwrap();
    let _ = new_sans.key_pem.take();
    assert_ne!(pki::server_identity(&new_sans.cert_pem), Some(id));
    assert_eq!(pki::server_identity("pas un certificat"), None);
}

// --- Demande de signature (CSR) -------------------------------------------

/// CSR RSA 2048 produite par `openssl req -new -newkey rsa:2048` (cle privee
/// jetee aussitot) : rcgen avec ring ne sait pas generer de cle RSA.
const RSA_CSR_PEM: &str = "-----BEGIN CERTIFICATE REQUEST-----
MIICWDCCAUACAQAwEzERMA8GA1UEAwwIcnNhLXRlc3QwggEiMA0GCSqGSIb3DQEB
AQUAA4IBDwAwggEKAoIBAQC37zw5pyYrzfSGM92A1/k1ajJk4XrPQ2KTjjfFB/mV
ZFiF7CqugiyYrovck43pRG1YRc3CuGu6NUfHmX9WIRnT7GPtdMIHy8If5yzm68RT
Jw0BduAY+hfh7teBRw9WHDPiynBlDpFpIIY2qEH3gJQAZZdza/oSIHEVF6b3sRsO
CQ/Hc2wJE7pIQx/wz23xRgtbHP1sm7agEojqVJfUE/UJOs6dr1Vc0tHOEzf4dxdj
AxYD39wTwkkyvYR1x1Q9CS38wuohMqbT7m8UggLT4+37773+kA38Cdfi/51iN2l3
/+He0LlprZ6DT2DoOBwQy3BN3y78DIv+1zxL0AXXtixjAgMBAAGgADANBgkqhkiG
9w0BAQsFAAOCAQEAlTUv9P/nJeebhYYJf3AVCRIVBraTHYLolRa1rLUVAIFyf1f9
7210u9l0wxCbn4ubr9LmhDBis8+DPig9eXbc8l9gyYBmWKep28X1J/3AAWKKeAiu
2t5SvkGGSPc55nCEDAXEQ2tuwgZ7i3namVUBjBj653NaaEGjXE7utMQA5wtdbLae
sjxgGw5W1x5uax6p+Ye+nBkIAAURigB6bAINXUmVrHfJzxHfXF676iIOgHta0XuC
XA1mWyABPrIg5OIY5DvIRfGGOcVGVjoWX8RogaVcUKGSyqFN2Jx/aTz1yJkT3s6N
qfLK9mtt0psOzSv5+oRmZ7dxJaxOZ85/xTy19w==
-----END CERTIFICATE REQUEST-----
";

/// Base64 standard avec remplissage (pour forger des PEM dans les tests).
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn to_pem(label: &str, der: &[u8]) -> String {
    let b64 = base64(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn csr_for(key: &KeyPair, params: &rcgen::CertificateParams) -> String {
    params.serialize_request(key).unwrap().pem().unwrap()
}

#[test]
fn base64_helper_matches_rcgen_pem() {
    let key = pki::AgentKey::generate().unwrap();
    let pem = key.csr_pem().unwrap();
    let der = parse_pem(&pem);
    assert_eq!(
        to_pem("CERTIFICATE REQUEST", &der),
        pem.replace("\r\n", "\n")
    );
}

#[test]
fn csr_roundtrip_gives_the_agent_public_key() {
    let key = pki::AgentKey::generate().unwrap();
    let pem = key.csr_pem().unwrap();
    assert!(pem.len() <= pki::MAX_CSR_PEM_BYTES);
    assert_eq!(pki::csr_public_key(&pem).unwrap(), key.public_key_der());

    // Sujet vide, aucune extension demandee.
    let der = parse_pem(&pem);
    let (rest, csr) =
        x509_parser::certification_request::X509CertificationRequest::from_der(&der).unwrap();
    assert!(rest.is_empty());
    assert_eq!(csr.certification_request_info.subject.iter().count(), 0);
    assert!(
        csr.requested_extensions()
            .is_none_or(|mut e| e.next().is_none())
    );

    // Une seconde CSR de la meme cle donne la meme cle publique.
    let again = key.csr_pem().unwrap();
    assert_eq!(pki::csr_public_key(&again).unwrap(), key.public_key_der());
}

#[test]
fn csr_with_bad_signature_is_refused() {
    let key = pki::AgentKey::generate().unwrap();
    let mut der = parse_pem(&key.csr_pem().unwrap());
    // Le dernier octet appartient a la signature (BIT STRING finale).
    let last = der.len() - 1;
    der[last] ^= 0x01;
    assert!(pki::csr_public_key(&to_pem("CERTIFICATE REQUEST", &der)).is_err());
}

#[test]
fn csr_with_rsa_key_is_refused() {
    // La CSR RSA est bien formee et correctement signee : seule la cle est en cause.
    assert!(pki::csr_public_key(RSA_CSR_PEM).is_err());
}

#[test]
fn csr_with_other_curve_or_ed25519_is_refused() {
    let params = rcgen::CertificateParams::default();
    for alg in [&rcgen::PKCS_ECDSA_P384_SHA384, &rcgen::PKCS_ED25519] {
        let key = KeyPair::generate_for(alg).unwrap();
        let pem = csr_for(&key, &params);
        assert!(
            pki::csr_public_key(&pem).is_err(),
            "{alg:?} doit etre refusee"
        );
    }
}

#[test]
fn oversized_csr_is_refused() {
    // CSR valide, mais grossie par une longue liste de SAN demandes.
    let key = KeyPair::generate().unwrap();
    let sans: Vec<String> = (0..200).map(|i| format!("nom-{i}.example.test")).collect();
    let params = rcgen::CertificateParams::new(sans).unwrap();
    let pem = csr_for(&key, &params);
    assert!(pem.len() > pki::MAX_CSR_PEM_BYTES);
    assert!(pki::csr_public_key(&pem).is_err());

    // Une CSR valide noyee dans des blancs au-dela de la limite aussi.
    let agent = pki::AgentKey::generate().unwrap();
    let padded = format!(
        "{}{}",
        agent.csr_pem().unwrap(),
        "\n".repeat(pki::MAX_CSR_PEM_BYTES)
    );
    assert!(pki::csr_public_key(&padded).is_err());
}

#[test]
fn csr_with_several_blocks_or_extra_bytes_is_refused() {
    let key = pki::AgentKey::generate().unwrap();
    let pem = key.csr_pem().unwrap();
    let der = parse_pem(&pem);
    let other = pki::AgentKey::generate().unwrap().csr_pem().unwrap();

    let mut der_with_tail = der.clone();
    der_with_tail.push(0);
    let cases = [
        ("deux blocs", format!("{pem}{other}")),
        ("texte avant", format!("bonjour\n{pem}")),
        ("texte apres", format!("{pem}fin\n")),
        (
            "octets DER en trop",
            to_pem("CERTIFICATE REQUEST", &der_with_tail),
        ),
        ("mauvaise etiquette", to_pem("CERTIFICATE", &der)),
        (
            "fin d'une autre etiquette",
            pem.replace(
                "-----END CERTIFICATE REQUEST-----",
                "-----END CERTIFICATE-----",
            ),
        ),
        (
            "ancienne etiquette",
            to_pem("NEW CERTIFICATE REQUEST", &der),
        ),
    ];
    for (name, input) in cases {
        assert!(
            pki::csr_public_key(&input).is_err(),
            "{name} doit etre refuse"
        );
    }
    // Fins de ligne LF ou CRLF, avec ou sans saut de ligne final : acceptees.
    let lf = pem.replace("\r\n", "\n");
    let crlf = lf.replace('\n', "\r\n");
    assert_eq!(pki::csr_public_key(&lf).unwrap(), key.public_key_der());
    assert_eq!(pki::csr_public_key(&crlf).unwrap(), key.public_key_der());
    assert_eq!(
        pki::csr_public_key(pem.trim_end()).unwrap(),
        key.public_key_der()
    );
}

#[test]
fn hostile_csr_inputs_are_refused_without_panic() {
    let key = pki::AgentKey::generate().unwrap();
    let pem = key.csr_pem().unwrap();
    let der = parse_pem(&pem);
    let ca = Ca::generate("CA").unwrap();

    let fixed = [
        String::new(),
        "\n".into(),
        "pas une CSR".into(),
        "-----BEGIN CERTIFICATE REQUEST-----\n".into(),
        "-----BEGIN CERTIFICATE REQUEST-----\n-----END CERTIFICATE REQUEST-----\n".into(),
        "-----BEGIN CERTIFICATE REQUEST-----\n@@@@\n-----END CERTIFICATE REQUEST-----\n".into(),
        "-----BEGIN CERTIFICATE REQUEST-----\nMIIB\n-----END CERTIFICATE REQUEST-----\n".into(),
        "-----BEGIN -----\n-----END -----\n".into(),
        "-----BEGIN CERTIFICATE REQUEST".into(),
        "----------\n".into(),
        "\u{0}\u{1}\u{ff}é€".into(),
        to_pem("CERTIFICATE REQUEST", &[]),
        to_pem("CERTIFICATE REQUEST", &[0x30]),
        to_pem("CERTIFICATE REQUEST", &[0x30, 0x84, 0xff, 0xff, 0xff, 0xff]),
        to_pem("CERTIFICATE REQUEST", &[0x30; 64]),
        to_pem("CERTIFICATE REQUEST", &parse_pem(ca.cert_pem())),
        ca.cert_pem().to_string(),
    ];
    for input in &fixed {
        assert!(
            pki::csr_public_key(input).is_err(),
            "{input:?} doit etre refuse"
        );
    }

    // Chaque troncature du DER est refusee.
    for len in 0..der.len() {
        let input = to_pem("CERTIFICATE REQUEST", &der[..len]);
        assert!(pki::csr_public_key(&input).is_err(), "troncature a {len}");
    }
    // Chaque octet altere : refus, ou (si l'alteration ne touche pas le
    // contenu signe ni la cle) la meme cle publique, jamais une autre.
    for i in 0..der.len() {
        for flip in [0x01u8, 0x80, 0xff] {
            let mut mutated = der.clone();
            mutated[i] ^= flip;
            if let Ok(spki) = pki::csr_public_key(&to_pem("CERTIFICATE REQUEST", &mutated)) {
                assert_eq!(spki, key.public_key_der(), "octet {i} ^ {flip:#x}");
            }
        }
    }
    // Chaque troncature du texte PEM est refusee sans panique.
    for (i, _) in pem.char_indices() {
        let _ = pki::csr_public_key(&pem[..i]);
    }
}

#[test]
fn issued_cert_ignores_the_csr_subject_and_san() {
    let key = KeyPair::generate().unwrap();
    let other = ServerId::new();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, other.to_string());
    params.subject_alt_names = vec![rcgen::SanType::URI(
        format!("{}{other}", pki::AGENT_SAN_PREFIX)
            .try_into()
            .unwrap(),
    )];
    let pem = csr_for(&key, &params);

    let spki = pki::csr_public_key(&pem).unwrap();
    assert_eq!(spki, key.subject_public_key_info());

    let ca = Ca::generate("CA").unwrap();
    let id = ServerId::new();
    let bundle = ca.issue_agent_cert(id, &spki).unwrap();
    let der = parse_pem(&bundle.cert_pem);
    assert_eq!(pki::agent_id_from_cert(&der), Some(id));
    let (_, cert) = X509Certificate::from_der(&der).unwrap();
    let cn = cert
        .subject()
        .iter_common_name()
        .next()
        .unwrap()
        .as_str()
        .unwrap();
    assert_eq!(cn, id.to_string());
    // L'autre identifiant n'apparait nulle part dans le certificat emis.
    let other = other.to_string();
    assert!(!der.windows(other.len()).any(|w| w == other.as_bytes()));
}

// --- CSR forgees octet par octet (revue T04, tour 1) ------------------------

/// AlgorithmIdentifier `ecdsa-with-SHA256`, sans parametres (RFC 5758).
const ALG_ECDSA_SHA256: &[u8] = &[
    0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
];
/// `ecdsa-with-SHA384`, sans parametres.
const ALG_ECDSA_SHA384: &[u8] = &[
    0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03,
];
/// `ecdsa-with-SHA256` suivi de parametres `NULL` (interdits par RFC 5758).
const ALG_ECDSA_SHA256_NULL: &[u8] = &[
    0x30, 0x0c, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02, 0x05, 0x00,
];

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let n = content.len();
    let mut out = vec![tag];
    match n {
        0..=0x7f => out.push(n as u8),
        0x80..=0xff => out.extend([0x81, n as u8]),
        _ => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend_from_slice(content);
    out
}

/// CSR PEM forgee : version 0, sujet vide, cle `spki` telle quelle, aucun
/// attribut ; `certificationRequestInfo` signe par `signer`, algorithme
/// annonce `alg`.
fn forged_csr(spki: &[u8], signer: &KeyPair, alg: &[u8]) -> String {
    use rcgen::SigningKey;
    let mut info = vec![0x02, 0x01, 0x00, 0x30, 0x00];
    info.extend_from_slice(spki);
    info.extend([0xa0, 0x00]);
    let info = tlv(0x30, &info);
    let mut sig = vec![0x00];
    sig.extend(signer.sign(&info).unwrap());
    let mut body = info;
    body.extend_from_slice(alg);
    body.extend(tlv(0x03, &sig));
    to_pem("CERTIFICATE REQUEST", &tlv(0x30, &body))
}

fn refusal(pem: &str) -> String {
    pki::csr_public_key(pem).unwrap_err().to_string()
}

#[test]
fn forged_csr_helper_builds_an_accepted_csr() {
    let key = KeyPair::generate().unwrap();
    let spki = key.subject_public_key_info();
    let pem = forged_csr(&spki, &key, ALG_ECDSA_SHA256);
    assert_eq!(pki::csr_public_key(&pem).unwrap(), spki);
}

#[test]
fn csr_key_is_returned_in_canonical_form() {
    let agent = pki::AgentKey::generate().unwrap();
    let spki = pki::csr_public_key(&agent.csr_pem().unwrap()).unwrap();
    assert_eq!(spki.len(), 91);
    assert_eq!(spki, agent.public_key_der());

    let ca = Ca::generate("CA").unwrap();
    let bundle = ca.issue_agent_cert(ServerId::new(), &spki).unwrap();
    let cert_spki = pki::public_key_der(&parse_pem(&bundle.cert_pem)).unwrap();
    assert_eq!(cert_spki, spki);
    assert_eq!(pki::sha256(&cert_spki), pki::sha256(agent.public_key_der()));
}

#[test]
fn csr_key_with_extra_bytes_in_its_sequence_is_refused() {
    let key = KeyPair::generate().unwrap();
    let spki = key.subject_public_key_info();
    // SEQUENCE { alg, BIT STRING, 00 00 } : longueur 0x59 + 2.
    let mut inner = spki[2..].to_vec();
    inner.extend([0x00, 0x00]);
    let forged = tlv(0x30, &inner);
    assert!(pki::csr_public_key(&forged_csr(&forged, &key, ALG_ECDSA_SHA256)).is_err());
}

#[test]
fn csr_key_with_nonzero_unused_bits_is_refused() {
    // Le dernier octet du point doit etre pair pour qu'un bit inutilise
    // reste un DER admis par le parseur.
    let (key, mut spki) = loop {
        let key = KeyPair::generate().unwrap();
        let spki = key.subject_public_key_info();
        if spki[90] & 1 == 0 {
            break (key, spki);
        }
    };
    assert_eq!(&spki[23..27], &[0x03, 0x42, 0x00, 0x04]);
    spki[25] = 0x01;
    assert!(pki::csr_public_key(&forged_csr(&spki, &key, ALG_ECDSA_SHA256)).is_err());
}

#[test]
fn csr_key_of_a_signed_by_b_is_refused() {
    let a = KeyPair::generate().unwrap();
    let b = KeyPair::generate().unwrap();
    let pem = forged_csr(&a.subject_public_key_info(), &b, ALG_ECDSA_SHA256);
    assert!(refusal(&pem).contains("signature invalide"));
}

#[test]
fn csr_p256_with_other_signature_algorithm_is_refused() {
    let key = KeyPair::generate().unwrap();
    let spki = key.subject_public_key_info();
    for alg in [ALG_ECDSA_SHA384, ALG_ECDSA_SHA256_NULL] {
        let pem = forged_csr(&spki, &key, alg);
        assert!(
            refusal(&pem).contains("algorithme de signature"),
            "{alg:02x?}"
        );
    }
}

/// Reprise d'un enrolement interrompu (`ciphera-agent join`) : la cle relue
/// depuis `agent.key` donne la meme cle publique et des CSR de cette cle ;
/// un PEM qui n'est pas une cle P-256 est refuse.
#[test]
fn agent_key_reloads_from_its_pem() {
    let key = pki::AgentKey::generate().unwrap();
    let again = pki::AgentKey::from_pem(key.key_pem()).unwrap();
    assert_eq!(again.public_key_der(), key.public_key_der());
    assert_eq!(again.key_pem(), key.key_pem());
    let csr = again.csr_pem().unwrap();
    assert_eq!(pki::csr_public_key(&csr).unwrap(), key.public_key_der());
    assert!(pki::AgentKey::from_pem("pas une cle").is_err());
    let ca = Ca::generate("t").unwrap();
    assert!(pki::AgentKey::from_pem(ca.cert_pem()).is_err());
}
