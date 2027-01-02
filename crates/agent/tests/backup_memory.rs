//! Memoire et disque du flux des sauvegardes (B05, D14). Ce binaire de test
//! a son propre compteur d'allocation ; ses tests passent l'un apres
//! l'autre, pour que le pic mesure soit le leur.
//!
//! La memoire de zstd (code C, `malloc`) n'est pas comptee : elle est bornee
//! par le niveau 3 et, a la lecture, par `window_log_max`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use ciphera_agent::backup::manifest_for;
use ciphera_agent::backup::pipeline::{self, PartSink};
use shared::backups::{ManifestSource, PART_SIZE};
use tokio::io::{AsyncRead, ReadBuf};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY : delegue a l'allocateur du systeme, avec les memes arguments.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Un test a la fois dans ce binaire.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const MIB: usize = 1024 * 1024;

/// Source incompressible, lente : un morceau de 64 Kio par lecture, et une
/// pause toutes les 256 lectures.
struct Slow {
    state: u64,
    left: u64,
    reads: u32,
    pause: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Slow {
    fn new(len: u64) -> Self {
        Self {
            state: 0x9e37_79b9_7f4a_7c15,
            left: len,
            reads: 0,
            pause: None,
        }
    }
}

impl AsyncRead for Slow {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if let Some(pause) = self.pause.as_mut() {
            if pause.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.pause = None;
        }
        let n = (buf.remaining() as u64).min(self.left).min(64 * 1024) as usize;
        let mut chunk = [0u8; 64 * 1024];
        for word in chunk[..n].chunks_mut(8) {
            self.state ^= self.state << 13;
            self.state ^= self.state >> 7;
            self.state ^= self.state << 17;
            word.copy_from_slice(&self.state.to_le_bytes()[..word.len()]);
        }
        buf.put_slice(&chunk[..n]);
        self.left -= n as u64;
        self.reads += 1;
        if self.reads.is_multiple_of(256) {
            self.pause = Some(Box::pin(tokio::time::sleep(Duration::from_millis(1))));
        }
        Poll::Ready(Ok(()))
    }
}

/// Destination qui jette les parties, lentement.
struct Discard {
    parts: usize,
}

impl PartSink for Discard {
    async fn put(&mut self, part: u16, bytes: Bytes) -> Result<String, &'static str> {
        assert!(bytes.len() <= PART_SIZE);
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(bytes);
        self.parts += 1;
        Ok(format!("\"{part}\""))
    }
}

fn manifest() -> shared::backups::Manifest {
    manifest_for(
        ManifestSource::Volumes {
            names: vec!["donnees".to_string()],
        },
        "env",
    )
}

/// Fichiers d'un dossier (chemin relatif, taille), recursivement. Les dates
/// ne sont pas comparees : un editeur ouvert sur le crate les change.
fn snapshot(root: &Path) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(path.clone());
            }
            let rel = path.strip_prefix(root).unwrap().display().to_string();
            out.insert(rel, if meta.is_dir() { 0 } else { meta.len() });
        }
    }
    out
}

async fn seal(len: u64) -> usize {
    let identity = age::x25519::Identity::generate();
    let mut sink = Discard { parts: 0 };
    pipeline::seal(
        &manifest(),
        Slow::new(len),
        &[identity.to_public()],
        &mut sink,
    )
    .await
    .unwrap();
    sink.parts
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_is_bounded() {
    let _serial = SERIAL.lock().await;
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let parts = seal(1024 * MIB as u64).await;
    assert_eq!(parts, 1024 / 32 + 1);
    let peak = PEAK.load(Ordering::Relaxed).saturating_sub(base);
    assert!(peak < 96 * MIB, "pic de {} Mio", peak / MIB);
}

/// Variable qui marque le processus enfant du test du disque.
const DISK_CHILD: &str = "CIPHERA_TEST_DISK_CHILD";

/// La sauvegarde tourne dans un processus enfant dont le dossier courant et
/// les dossiers temporaires (`TMPDIR`, `TEMP`, `TMP`) pointent vers un
/// dossier neuf : il doit rester vide. Le dossier du crate aussi doit rester
/// inchange.
#[test]
fn no_file_written_on_the_node() {
    if std::env::var_os(DISK_CHILD).is_some() {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                // Verifie que l'enfant voit bien le dossier prepare.
                assert_eq!(
                    std::env::temp_dir().canonicalize().unwrap(),
                    std::env::current_dir().unwrap().canonicalize().unwrap()
                );
                seal(100 * MIB as u64).await;
            });
        return;
    }
    let _serial = SERIAL.blocking_lock();
    let scratch =
        std::env::temp_dir().join(format!("ciphera-b05-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&scratch).unwrap();
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let before = snapshot(crate_dir);
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "no_file_written_on_the_node", "--test-threads=1"])
        .env(DISK_CHILD, "1")
        .env("TMPDIR", &scratch)
        .env("TEMP", &scratch)
        .env("TMP", &scratch)
        .current_dir(&scratch)
        .output()
        .unwrap();
    let written = snapshot(&scratch);
    let after = snapshot(crate_dir);
    std::fs::remove_dir_all(&scratch).unwrap();
    assert!(
        out.status.success(),
        "enfant en echec : {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(written.is_empty(), "fichiers ecrits : {written:?}");
    assert_eq!(before, after);
}
