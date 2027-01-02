//! Client S3 du plan de controle contre un vrai serveur S3 : SeaweedFS,
//! epingle par digest, lance par le job CI `s3-it` sur le pont Docker. La
//! garde refuse la boucle locale : l'endpoint est l'adresse privee du
//! conteneur (`allow_private`).
//!
//! Variables (cles tirees au hasard par le job) :
//! - `CIPHERA_TEST_S3_ENDPOINT` : `http://<adresse du conteneur>:8333` ;
//! - `CIPHERA_TEST_S3_ACCESS_KEY`, `CIPHERA_TEST_S3_SECRET_KEY` ;
//! - `CIPHERA_TEST_S3_BUCKET` : bucket deja cree.
#![cfg(unix)]

use std::sync::Arc;

use control_plane::domain::backups::Credentials;
use control_plane::domain::backups::s3::{Bucket, S3, S3Error};
use control_plane::domain::domains::SystemResolver;
use zeroize::Zeroizing;

const MIB: usize = 1024 * 1024;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} absente : job CI s3-it"))
}

fn random_hex(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    aws_lc_rs::rand::fill(&mut bytes).unwrap();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn bucket(prefix: &str, credentials: Credentials) -> Bucket {
    Bucket {
        endpoint: shared::backups::parse_endpoint(&env("CIPHERA_TEST_S3_ENDPOINT"), true)
            .expect("endpoint de test"),
        region: "us-east-1".into(),
        name: env("CIPHERA_TEST_S3_BUCKET"),
        prefix: prefix.into(),
        path_style: true,
        credentials,
    }
}

fn test_credentials() -> Credentials {
    Credentials {
        access_key: Zeroizing::new(env("CIPHERA_TEST_S3_ACCESS_KEY")),
        secret_key: Zeroizing::new(env("CIPHERA_TEST_S3_SECRET_KEY")),
    }
}

/// Client du role de l'agent : URL presignees seulement, sans proxy.
fn node_client() -> reqwest::Client {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(shared::tls::provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap()
}

/// Envoie `bytes` en parties de 5 Mio (minimum de S3 sauf la derniere) par
/// URL presignees, puis clot l'envoi.
async fn upload(s3: &S3, b: &Bucket, key: &str, bytes: &[u8]) {
    let id = s3.create_multipart(b, key).await.unwrap();
    let http = node_client();
    let mut etags = vec![];
    for (i, chunk) in bytes.chunks(5 * MIB).enumerate() {
        let part = u16::try_from(i + 1).unwrap();
        let url = s3.presign_part(b, key, &id, part).unwrap();
        let res = http
            .put(url.expose())
            .body(chunk.to_vec())
            .send()
            .await
            .map_err(|e| e.without_url())
            .unwrap();
        assert!(
            res.status().is_success(),
            "partie {part} : {}",
            res.status()
        );
        etags.push(res.headers()["etag"].to_str().unwrap().to_owned());
    }
    let parts: Vec<(u16, &str)> = etags
        .iter()
        .enumerate()
        .map(|(i, e)| (u16::try_from(i + 1).unwrap(), e.as_str()))
        .collect();
    s3.complete_multipart(b, key, &id, &parts).await.unwrap();
}

#[tokio::test]
#[ignore = "serveur S3 requis (CIPHERA_TEST_S3_*) : job CI s3-it"]
async fn multipart_head_conditional_get_abort_and_delete_prefix_via_s3() {
    let s3 = S3::new(true, Arc::new(SystemResolver));
    let prefix = format!("it-{}/", random_hex(6));
    let b = bucket(&prefix, test_credentials());
    s3.test(&b).await.unwrap();

    // Multipart complet de 3 parties par URL presignees.
    let key = format!("{prefix}ciphera/{}/objet.cphb.zst.age", random_hex(8));
    let data: Vec<u8> = (0..10 * MIB + 1024).map(|i| (i % 251) as u8).collect();
    upload(&s3, &b, &key, &data).await;

    // `head` : taille exacte et ETag.
    let (size, etag) = s3.head(&b, &key).await.unwrap().expect("objet present");
    assert_eq!(size, data.len() as u64);
    assert!(!etag.is_empty());

    // Lecture par URL presignee : `If-Match` d'un autre ETag refuse (412).
    let http = node_client();
    let get = s3.presign_get(&b, &key).unwrap();
    let res = http
        .get(get.expose())
        .header("if-match", "\"0123456789abcdef\"")
        .send()
        .await
        .map_err(|e| e.without_url())
        .unwrap();
    assert_eq!(res.status().as_u16(), 412);
    let res = http
        .get(get.expose())
        .header("if-match", &etag)
        .send()
        .await
        .map_err(|e| e.without_url())
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let body = res.bytes().await.map_err(|e| e.without_url()).unwrap();
    assert!(body.as_ref() == data.as_slice(), "contenu relu identique");

    // `abort` ne laisse rien : ni objet, ni envoi a clore.
    let aborted = format!("{prefix}ciphera/{}/abandon.cphb.zst.age", random_hex(8));
    let id = s3.create_multipart(&b, &aborted).await.unwrap();
    let url = s3.presign_part(&b, &aborted, &id, 1).unwrap();
    let res = http
        .put(url.expose())
        .body(vec![7u8; 1024])
        .send()
        .await
        .map_err(|e| e.without_url())
        .unwrap();
    assert!(res.status().is_success());
    let part_etag = res.headers()["etag"].to_str().unwrap().to_owned();
    s3.abort_multipart(&b, &aborted, &id).await.unwrap();
    assert_eq!(s3.head(&b, &aborted).await.unwrap(), None);
    assert!(
        s3.complete_multipart(&b, &aborted, &id, &[(1, part_etag.as_str())])
            .await
            .is_err()
    );

    // `delete_prefix` borne : 4 objets sous le prefixe, 2 puis 2, puis 0.
    for i in 0..3 {
        let small = format!("{prefix}ciphera/lot/{i}.cphb.zst.age");
        upload(&s3, &b, &small, &[i as u8; 64]).await;
    }
    let root = format!("{prefix}ciphera/");
    assert_eq!(s3.delete_prefix(&b, &root, 2).await.unwrap(), 2);
    assert_eq!(s3.delete_prefix(&b, &root, 1000).await.unwrap(), 2);
    assert_eq!(s3.delete_prefix(&b, &root, 1000).await.unwrap(), 0);
    assert_eq!(s3.head(&b, &key).await.unwrap(), None);
    s3.delete(&b, &key).await.unwrap();
}

#[tokio::test]
#[ignore = "serveur S3 requis (CIPHERA_TEST_S3_*) : job CI s3-it"]
async fn wrong_keys_are_denied_via_s3() {
    let s3 = S3::new(true, Arc::new(SystemResolver));
    let wrong = Credentials {
        access_key: Zeroizing::new(random_hex(10).to_uppercase()),
        secret_key: Zeroizing::new(random_hex(20)),
    };
    let b = bucket("it-refus/", wrong);
    assert_eq!(s3.test(&b).await.unwrap_err(), S3Error::Denied);
    // Sans le reglage, l'adresse privee du conteneur est refusee.
    let strict = S3::new(false, Arc::new(SystemResolver));
    assert!(matches!(
        strict.test(&bucket("it-refus/", test_credentials())).await,
        Err(S3Error::Refused(_))
    ));
}
