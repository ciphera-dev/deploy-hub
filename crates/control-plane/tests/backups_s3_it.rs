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
use control_plane::domain::backups::s3::{Bucket, Purge, S3, S3Error};
use control_plane::domain::domains::SystemResolver;
use proto::{PartEtag, PresignedUrl};
use shared::backups::object_key;
use shared::ids::ServerId;
use uuid::Uuid;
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

/// URL en clair, comme l'agent la lit (reseau prive admis).
fn text(url: &PresignedUrl) -> String {
    url.checked(true)
        .expect("URL presignee admise")
        .as_str()
        .to_owned()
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
            .put(text(&url))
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
        etags.push(PartEtag {
            part,
            etag: res.headers()["etag"].to_str().unwrap().to_owned(),
        });
    }
    s3.complete_multipart(b, key, &id, &etags).await.unwrap();
}

#[tokio::test]
#[ignore = "serveur S3 requis (CIPHERA_TEST_S3_*) : job CI s3-it"]
async fn multipart_head_conditional_get_abort_and_typed_delete_via_s3() {
    let s3 = S3::new(true, Arc::new(SystemResolver));
    let prefix = format!("it-{}/", random_hex(6));
    let b = bucket(&prefix, test_credentials());
    s3.test(&b).await.unwrap();

    // Multipart complet de 3 parties par URL presignees.
    let server = ServerId(Uuid::new_v4());
    let set = Uuid::new_v4();
    let key = object_key(&prefix, server, set, Uuid::new_v4());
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
        .get(text(&get))
        .header("if-match", "\"0123456789abcdef\"")
        .send()
        .await
        .map_err(|e| e.without_url())
        .unwrap();
    assert_eq!(res.status().as_u16(), 412);
    let res = http
        .get(text(&get))
        .header("if-match", &etag)
        .send()
        .await
        .map_err(|e| e.without_url())
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let body = res.bytes().await.map_err(|e| e.without_url()).unwrap();
    assert!(body.as_ref() == data.as_slice(), "contenu relu identique");

    // `abort` ne laisse rien : ni objet, ni envoi a clore.
    let aborted = object_key(&prefix, server, Uuid::new_v4(), Uuid::new_v4());
    let id = s3.create_multipart(&b, &aborted).await.unwrap();
    let url = s3.presign_part(&b, &aborted, &id, 1).unwrap();
    let res = http
        .put(text(&url))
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
        s3.complete_multipart(
            &b,
            &aborted,
            &id,
            &[PartEtag {
                part: 1,
                etag: part_etag
            }]
        )
        .await
        .is_err()
    );

    // Suppression typee et bornee : l'objet du jeu, puis 3 objets d'un
    // autre jeu du serveur, 2 puis 1, puis rien.
    let lot = Uuid::new_v4();
    for i in 0..3u8 {
        let small = object_key(&prefix, server, lot, Uuid::new_v4());
        upload(&s3, &b, &small, &[i; 64]).await;
    }
    let done = |deleted| Purge {
        deleted,
        error: None,
    };
    assert_eq!(s3.delete_set(&b, server, set, 1000).await, done(1));
    assert_eq!(s3.head(&b, &key).await.unwrap(), None);
    assert_eq!(s3.delete_server(&b, server, 2).await, done(2));
    assert_eq!(s3.delete_server(&b, server, 1000).await, done(1));
    assert_eq!(s3.delete_server(&b, server, 1000).await, done(0));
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
