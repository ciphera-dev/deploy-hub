//! Flux chiffre des sauvegardes (B05) : chiffrement, decoupage et lecture,
//! avec une destination des parties en memoire et sans reseau. Les
//! travaux (`Backups`) sont testes avec une source qui n'avance pas.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use ciphera_agent::backup::pipeline::{self, PartSink};
use ciphera_agent::backup::{Backups, SourceRead, Sources, manifest_for};
use proto::{
    AgentToControl, Applied, BackupOutcome, BackupSource, BackupSpec, RestoreSpec,
    backup_messages as msg,
};
use sha2::{Digest, Sha256};
use shared::backups::{FORMAT, Manifest, ManifestSource, PART_SIZE};
use shared::databases::Engine;
use shared::ids::DatabaseId;
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::sync::mpsc;
use uuid::Uuid;

/// Octets pseudo-aleatoires (incompressibles), reproductibles.
struct Noise {
    state: u64,
    left: u64,
}

impl Noise {
    fn new(seed: u64, len: u64) -> Self {
        Self {
            state: seed | 1,
            left: len,
        }
    }

    fn fill(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            self.state ^= self.state << 13;
            self.state ^= self.state >> 7;
            self.state ^= self.state << 17;
            chunk.copy_from_slice(&self.state.to_le_bytes()[..chunk.len()]);
        }
    }
}

impl AsyncRead for Noise {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let n = (buf.remaining() as u64).min(self.left).min(64 * 1024) as usize;
        let mut chunk = vec![0u8; n];
        self.fill(&mut chunk);
        self.left -= n as u64;
        buf.put_slice(&chunk);
        Poll::Ready(Ok(()))
    }
}

fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    Noise::new(seed, len as u64).fill(&mut out);
    out
}

/// Parties gardees en memoire, numeros verifies.
#[derive(Default)]
struct Memory(Vec<Bytes>);

impl PartSink for Memory {
    async fn put(&mut self, part: u16, bytes: Bytes) -> Result<String, &'static str> {
        assert_eq!(usize::from(part), self.0.len() + 1, "parties dans l'ordre");
        self.0.push(bytes);
        Ok(format!("\"etag-{part}\""))
    }
}

/// Manifeste de test, a date fixe.
fn manifest() -> Manifest {
    Manifest {
        created_at: 1_798_000_000,
        ..manifest_for(
            ManifestSource::Database {
                engine: Engine::Postgresql,
                version: Engine::Postgresql.versions()[0].version.to_string(),
            },
            "app",
        )
    }
}

/// Corps de lecture : l'objet en morceaux de `chunk` octets.
fn body(
    object: &[u8],
    chunk: usize,
) -> impl futures_util::Stream<Item = Result<Bytes, &'static str>> + Unpin + Send + 'static {
    let chunks: Vec<Result<Bytes, &'static str>> = object
        .chunks(chunk)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    futures_util::stream::iter(chunks)
}

fn sha(object: &[u8]) -> [u8; 32] {
    Sha256::digest(object).into()
}

async fn seal(
    payload: &[u8],
    recipients: &[age::x25519::Recipient],
) -> (pipeline::Sealed, Vec<u8>) {
    let mut memory = Memory::default();
    let sealed = pipeline::seal(&manifest(), payload, recipients, &mut memory)
        .await
        .unwrap();
    (sealed, memory.0.concat())
}

async fn read_all(
    object: &[u8],
    identity: &age::x25519::Identity,
    size: u64,
    sha256: [u8; 32],
) -> Result<(Manifest, Vec<u8>), &'static str> {
    let (m, mut data) = pipeline::open(body(object, 100_000), identity, size, sha256).await?;
    let mut all = Vec::new();
    data.read_to_end(&mut all)
        .await
        .map_err(|e| pipeline::failure(&e).unwrap_or("?"))?;
    Ok((m, all))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seal_then_open_round_trip() {
    let identity = age::x25519::Identity::generate();
    // Charge incompressible : 3 parties et demie de chiffre.
    let len = PART_SIZE * 7 / 2;
    let mut memory = Memory::default();
    let sealed = pipeline::seal(
        &manifest(),
        Noise::new(7, len as u64),
        &[identity.to_public()],
        &mut memory,
    )
    .await
    .unwrap();
    assert_eq!(sealed.parts.len(), 4);
    let object = memory.0.concat();
    assert_eq!(sealed.size, object.len() as u64);
    assert_eq!(sealed.sha256, sha(&object));
    let (m, data) = read_all(&object, &identity, sealed.size, sealed.sha256)
        .await
        .unwrap();
    assert_eq!(m, manifest());
    assert_eq!(m.format, FORMAT);
    assert_eq!(data.len(), len);
    assert_eq!(sha(&data), sha(&noise(7, len)));
}

#[tokio::test]
async fn two_recipients_each_decrypt() {
    let server = age::x25519::Identity::generate();
    let recovery = age::x25519::Identity::generate();
    let payload = noise(1, 300_000);
    let (sealed, object) = seal(&payload, &[server.to_public(), recovery.to_public()]).await;
    for identity in [&server, &recovery] {
        let (_, data) = read_all(&object, identity, sealed.size, sealed.sha256)
            .await
            .unwrap();
        assert_eq!(data, payload);
    }
}

#[tokio::test]
async fn wrong_identity_is_wrong_key() {
    let identity = age::x25519::Identity::generate();
    let other = age::x25519::Identity::generate();
    let (sealed, object) = seal(b"donnees", &[identity.to_public()]).await;
    let got = pipeline::verify(body(&object, 1000), &other, sealed.size, sealed.sha256).await;
    assert_eq!(got, Err(msg::WRONG_KEY));
}

/// Debut des blocs age : apres l'en-tete (`--- <mac>\n`) et le nonce de 16
/// octets.
fn payload_start(object: &[u8]) -> usize {
    let mac = object.windows(4).position(|w| w == b"\n---").unwrap() + 1;
    let end = mac + object[mac..].iter().position(|b| *b == b'\n').unwrap() + 1;
    end + 16
}

#[tokio::test]
async fn truncated_object_fails_integrity() {
    let identity = age::x25519::Identity::generate();
    let (sealed, object) = seal(&noise(2, 300_000), &[identity.to_public()]).await;
    let block = 64 * 1024 + 16;
    let cuts = [
        object.len() - 1,
        object.len() - 100,
        // Fin d'un bloc complet : seul le drapeau du dernier bloc l'attrape.
        payload_start(&object) + 2 * block,
    ];
    for cut in cuts {
        let truncated = &object[..cut];
        // Taille et empreinte de l'element : refus.
        let got =
            pipeline::verify(body(truncated, 4096), &identity, sealed.size, sealed.sha256).await;
        assert_eq!(got, Err(msg::INTEGRITY_FAILED), "coupe a {cut}");
        // Meme avec la taille et l'empreinte de l'objet coupe, age refuse.
        let got = pipeline::verify(
            body(truncated, 4096),
            &identity,
            truncated.len() as u64,
            sha(truncated),
        )
        .await;
        assert_eq!(got, Err(msg::INTEGRITY_FAILED), "coupe a {cut}");
        // La lecture ne se termine jamais normalement.
        assert!(
            read_all(truncated, &identity, truncated.len() as u64, sha(truncated))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn flipped_byte_fails_integrity() {
    let identity = age::x25519::Identity::generate();
    let (sealed, object) = seal(&noise(3, 200_000), &[identity.to_public()]).await;
    for at in [
        10,
        payload_start(&object) + 5,
        object.len() / 2,
        object.len() - 1,
    ] {
        let mut flipped = object.clone();
        flipped[at] ^= 0x01;
        let got =
            pipeline::verify(body(&flipped, 4096), &identity, sealed.size, sealed.sha256).await;
        assert_eq!(got, Err(msg::INTEGRITY_FAILED), "octet {at}");
        let got = pipeline::verify(
            body(&flipped, 4096),
            &identity,
            flipped.len() as u64,
            sha(&flipped),
        )
        .await;
        assert!(
            got == Err(msg::INTEGRITY_FAILED) || got == Err(msg::WRONG_KEY),
            "octet {at} : {got:?}"
        );
    }
}

#[tokio::test]
async fn sha256_or_size_mismatch_fails_before_reading() {
    let identity = age::x25519::Identity::generate();
    let (sealed, object) = seal(&noise(4, 500_000), &[identity.to_public()]).await;
    let mut wrong = sealed.sha256;
    wrong[0] ^= 1;
    assert_eq!(
        pipeline::verify(body(&object, 4096), &identity, sealed.size, wrong).await,
        Err(msg::INTEGRITY_FAILED)
    );
    assert_eq!(
        pipeline::verify(
            body(&object, 4096),
            &identity,
            sealed.size + 1,
            sealed.sha256
        )
        .await,
        Err(msg::INTEGRITY_FAILED)
    );
    // Taille depassee : echec des qu'elle l'est, bien avant la fin.
    let small = 1000;
    assert_eq!(
        pipeline::verify(body(&object, 4096), &identity, small, sealed.sha256).await,
        Err(msg::INTEGRITY_FAILED)
    );
    // La charge n'est jamais rendue jusqu'a une fin normale.
    assert_eq!(
        read_all(&object, &identity, sealed.size, wrong).await.err(),
        Some(msg::INTEGRITY_FAILED)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parts_are_32_mib_and_numbered_from_1() {
    let identity = age::x25519::Identity::generate();
    let len = PART_SIZE * 2 + PART_SIZE / 4;
    let mut memory = Memory::default();
    let sealed = pipeline::seal(
        &manifest(),
        Noise::new(5, len as u64),
        &[identity.to_public()],
        &mut memory,
    )
    .await
    .unwrap();
    assert_eq!(sealed.parts.len(), 3);
    for (i, p) in sealed.parts.iter().enumerate() {
        assert_eq!(usize::from(p.part), i + 1);
        assert_eq!(p.etag, format!("\"etag-{}\"", i + 1));
    }
    assert_eq!(memory.0[0].len(), PART_SIZE);
    assert_eq!(memory.0[1].len(), PART_SIZE);
    assert!(memory.0[2].len() < PART_SIZE);
    assert_eq!(
        sealed.size,
        memory.0.iter().map(|p| p.len() as u64).sum::<u64>()
    );
}

#[tokio::test]
async fn failing_source_is_dump_failed_and_never_finished() {
    struct Broken(usize);
    impl AsyncRead for Broken {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.0 == 0 {
                return Poll::Ready(Err(std::io::Error::other("exec")));
            }
            self.0 -= 1;
            buf.put_slice(&[1u8; 1000]);
            Poll::Ready(Ok(()))
        }
    }
    let identity = age::x25519::Identity::generate();
    let mut memory = Memory::default();
    let got = pipeline::seal(&manifest(), Broken(3), &[identity.to_public()], &mut memory).await;
    assert_eq!(got, Err(msg::DUMP_FAILED));
}

/// En-tete de trame zstd brute (un seul bloc brut) annoncant une fenetre de
/// 2^`window_log` octets, pour `content`.
fn zstd_frame(window_log: u8, content: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x28, 0xB5, 0x2F, 0xFD];
    // Descripteur : ni taille du contenu, ni segment unique, ni somme.
    frame.push(0x00);
    // Fenetre : exposant (log - 10), mantisse nulle.
    frame.push((window_log - 10) << 3);
    // Bloc brut, dernier : 1 | (0 << 1) | (taille << 3), 3 octets.
    let header = 1u32 | ((content.len() as u32) << 3);
    frame.extend_from_slice(&header.to_le_bytes()[..3]);
    frame.extend_from_slice(content);
    frame
}

fn encrypt(plain: &[u8], identity: &age::x25519::Identity) -> Vec<u8> {
    use std::io::Write;
    let recipient = identity.to_public();
    let encryptor =
        age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
            .unwrap();
    let mut out = Vec::new();
    let mut w = encryptor.wrap_output(&mut out).unwrap();
    w.write_all(plain).unwrap();
    w.finish().unwrap();
    out
}

#[tokio::test]
async fn oversized_zstd_window_is_refused() {
    let identity = age::x25519::Identity::generate();
    let mut content = manifest().to_line().unwrap();
    content.extend_from_slice(b"charge");
    // Temoin : la meme trame, fenetre de 8 Mio, se lit.
    let ok = encrypt(&zstd_frame(23, &content), &identity);
    let (m, data) = read_all(&ok, &identity, ok.len() as u64, sha(&ok))
        .await
        .unwrap();
    assert_eq!(m, manifest());
    assert_eq!(data, b"charge");
    // Fenetres de 16 Mio (juste au-dessus), 128 Mio (maximum du format
    // zstd standard) et 1 Gio : refusees avant toute allocation.
    for window_log in [24, 27, 30] {
        let big = encrypt(&zstd_frame(window_log, &content), &identity);
        let got = pipeline::verify(body(&big, 4096), &identity, big.len() as u64, sha(&big)).await;
        assert_eq!(got, Err(msg::INTEGRITY_FAILED), "fenetre 2^{window_log}");
    }
}

#[tokio::test]
async fn oversized_age_header_is_refused() {
    let identity = age::x25519::Identity::generate();
    // En-tete sans fin : des lignes de destinataire inconnues, bien
    // formees, au-dela de la borne.
    let mut object = b"age-encryption.org/v1\n".to_vec();
    while object.len() <= pipeline::MAX_HEADER_LEN + 4096 {
        object.extend_from_slice(b"-> grease\n\n");
    }
    // Puis le flux se bloque : sans limite, age attendrait la suite de
    // l'en-tete sans fin (objet annonce de 1 Gio).
    use futures_util::StreamExt;
    let stalled = body(&object, 4096).chain(futures_util::stream::pending());
    let got = tokio::time::timeout(
        Duration::from_secs(10),
        pipeline::verify(stalled, &identity, 1 << 30, sha(&object)),
    )
    .await
    .expect("refus sans attendre la suite");
    assert_eq!(got, Err(msg::INTEGRITY_FAILED));
}

#[tokio::test]
async fn manifest_newline_must_come_within_4096_bytes() {
    let identity = age::x25519::Identity::generate();
    let mut no_newline = vec![b' '; 5000];
    no_newline.extend_from_slice(b"\n");
    let mut plain = Vec::new();
    zstd::stream::copy_encode(&no_newline[..], &mut plain, 3).unwrap();
    let object = encrypt(&plain, &identity);
    let got = pipeline::verify(
        body(&object, 4096),
        &identity,
        object.len() as u64,
        sha(&object),
    )
    .await;
    assert_eq!(got, Err(msg::MANIFEST_MISMATCH));
}

// --- Travaux ---

/// Source qui n'avance jamais (travail en cours tant qu'il n'est pas
/// annule).
struct Stuck;

impl AsyncRead for Stuck {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Pending
    }
}

struct StuckSources;

impl Sources for StuckSources {
    async fn open(&self, _: &BackupSpec) -> Result<(ManifestSource, SourceRead), &'static str> {
        Ok((
            ManifestSource::Database {
                engine: Engine::Postgresql,
                version: Engine::Postgresql.versions()[0].version.to_string(),
            },
            Box::pin(Stuck),
        ))
    }

    async fn apply(&self, _: &RestoreSpec, _: &Manifest, _: SourceRead) -> Result<(), Applied> {
        Err(Applied::NotStarted)
    }
}

fn backup_spec() -> BackupSpec {
    BackupSpec {
        run_id: Uuid::new_v4(),
        source: BackupSource::Database {
            database_id: DatabaseId::from(Uuid::new_v4()),
        },
        source_name: "app".to_string(),
        recipients: vec![age::x25519::Identity::generate().to_public().to_string()],
        allow_private: false,
    }
}

async fn finished(out: &mut mpsc::Receiver<AgentToControl>) -> AgentToControl {
    loop {
        let m = tokio::time::timeout(Duration::from_secs(10), out.recv())
            .await
            .expect("rapport attendu")
            .expect("canal ouvert");
        if !matches!(m, AgentToControl::RunProgress { .. }) {
            return m;
        }
    }
}

#[tokio::test]
async fn second_job_is_busy() {
    let backups = Backups::new(Arc::new(StuckSources));
    let (outbox, mut out) = mpsc::channel(16);
    let first = backup_spec();
    let second = backup_spec();
    backups.start_backup(first.clone(), outbox.clone());
    backups.start_backup(second.clone(), outbox.clone());
    assert_eq!(
        finished(&mut out).await,
        AgentToControl::BackupFinished {
            run_id: second.run_id,
            outcome: BackupOutcome::Failed {
                message: msg::BUSY.to_string()
            },
        }
    );
    backups.cancel(first.run_id);
    assert!(matches!(
        finished(&mut out).await,
        AgentToControl::BackupFinished { run_id, .. } if run_id == first.run_id
    ));
}

#[tokio::test]
async fn session_end_frees_the_slot() {
    let backups = Backups::new(Arc::new(StuckSources));
    let (outbox, mut out) = mpsc::channel(16);
    let first = backup_spec();
    backups.start_backup(first.clone(), outbox.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Lien coupe : le transport appelle `cancel_current`.
    backups.cancel_current();
    // Emplacement libre tout de suite : l'ordre suivant n'a pas BUSY.
    let next = backup_spec();
    backups.start_backup(next.clone(), outbox.clone());
    assert_eq!(
        finished(&mut out).await,
        AgentToControl::BackupFinished {
            run_id: first.run_id,
            outcome: BackupOutcome::Failed {
                message: msg::CANCELLED.to_string()
            },
        }
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(out.try_recv().is_err(), "pas de BUSY");
    backups.cancel(next.run_id);
    assert!(matches!(
        finished(&mut out).await,
        AgentToControl::BackupFinished { run_id, .. } if run_id == next.run_id
    ));
    // Sans travail en cours : sans effet.
    backups.cancel_current();
}

#[tokio::test]
async fn duplicate_order_is_ignored_without_reply() {
    let backups = Backups::new(Arc::new(StuckSources));
    let (outbox, mut out) = mpsc::channel(16);
    let spec = backup_spec();
    backups.start_backup(spec.clone(), outbox.clone());
    // Ordre renvoye (reconnexion) : ni BUSY ni second travail.
    backups.start_backup(spec.clone(), outbox.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(out.try_recv().is_err(), "pas de reponse au doublon");
    backups.cancel(spec.run_id);
    assert!(matches!(
        finished(&mut out).await,
        AgentToControl::BackupFinished { run_id, .. } if run_id == spec.run_id
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(out.try_recv().is_err(), "un seul rapport");
}

#[tokio::test]
async fn cancel_stops_the_job() {
    let backups = Backups::new(Arc::new(StuckSources));
    let (outbox, mut out) = mpsc::channel(16);
    let spec = backup_spec();
    backups.start_backup(spec.clone(), outbox.clone());
    // Annulation d'un autre travail : sans effet.
    backups.cancel(Uuid::new_v4());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(out.try_recv().is_err());
    backups.cancel(spec.run_id);
    assert_eq!(
        finished(&mut out).await,
        AgentToControl::BackupFinished {
            run_id: spec.run_id,
            outcome: BackupOutcome::Failed {
                message: msg::CANCELLED.to_string()
            },
        }
    );
    // Emplacement libere : un nouveau travail est accepte.
    let next = backup_spec();
    backups.start_backup(next.clone(), outbox);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(out.try_recv().is_err(), "pas de BUSY");
    backups.cancel(next.run_id);
    assert!(matches!(
        finished(&mut out).await,
        AgentToControl::BackupFinished { run_id, .. } if run_id == next.run_id
    ));
}
