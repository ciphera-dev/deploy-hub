//! Flux d'un objet de sauvegarde (format `cphb1`, D4) : ligne de manifeste
//! puis charge, compressees par zstd (niveau 3), chiffrees par age pour des
//! destinataires X25519 publics, puis decoupees en parties de `PART_SIZE`
//! octets. Rien n'est ecrit sur le disque du noeud (D14, R69) : la memoire
//! tient au plus deux parties (`PARTS_IN_FLIGHT`), plus les tampons de zstd et
//! d'age.
//!
//! zstd et age sont synchrones : ils tournent dans un fil `spawn_blocking`,
//! relie a la partie asynchrone par des canaux bornes. A la lecture, le
//! decodeur zstd refuse une fenetre de plus de `2^ZSTD_WINDOW_LOG_MAX` octets
//! (trame forgee), et la taille et l'empreinte SHA-256 du chiffre sont
//! verifiees a la fin du flux : la charge n'est jamais rendue jusqu'a la fin
//! (`Ok(0)`) sans que tout soit verifie.
//!
//! Les erreurs sont des messages fixes de `proto::backup_messages`.

use std::fmt;
use std::future::Future;
use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt};
use proto::{PartEtag, backup_messages as msg};
use sha2::{Digest, Sha256};
use shared::backups::{MAX_MANIFEST_LEN, MAX_PARTS, Manifest, ManifestSource, PART_SIZE};
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};
use tokio::sync::{mpsc, oneshot};

/// Niveau de compression zstd (D4).
pub const ZSTD_LEVEL: i32 = 3;
/// Fenetre maximale du decodeur zstd : 2^23 octets, 8 Mio (D14).
pub const ZSTD_WINDOW_LOG_MAX: u32 = 23;
/// Parties en memoire au plus : une en cours d'envoi, une en remplissage.
pub const PARTS_IN_FLIGHT: usize = 2;
/// Morceaux lus ou rendus (source, clair dechiffre).
const CHUNK: usize = 64 * 1024;
/// Morceaux en attente dans chaque canal.
const DEPTH: usize = 4;

/// Objet envoye : taille et empreinte SHA-256 du chiffre, ETag de chaque
/// partie (de 1 a n).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sealed {
    pub size: u64,
    pub sha256: [u8; 32],
    pub parts: Vec<PartEtag>,
}

/// Destination des parties du chiffre, dans l'ordre (1, 2, …) : rend l'ETag
/// de la partie, ou un message fixe.
pub trait PartSink: Send {
    fn put(
        &mut self,
        part: u16,
        bytes: Bytes,
    ) -> impl Future<Output = Result<String, &'static str>> + Send;
}

/// Erreur d'entree-sortie portant un message fixe (source, lecture de
/// l'objet, integrite).
#[derive(Debug)]
struct Fixed(&'static str);

impl fmt::Display for Fixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Fixed {}

/// Erreur d'entree-sortie qui porte le message fixe `message`.
pub fn fixed_error(message: &'static str) -> io::Error {
    io::Error::other(Fixed(message))
}

/// Message fixe porte par une erreur de ce module (`fixed_error`), s'il y en
/// a un.
pub fn failure(e: &io::Error) -> Option<&'static str> {
    e.get_ref()
        .and_then(|inner| inner.downcast_ref::<Fixed>())
        .map(|f| f.0)
}

fn message_or(e: &io::Error, default: &'static str) -> &'static str {
    failure(e).unwrap_or(default)
}

// --- Chiffrement et decoupage ---

/// Entree du fil de chiffrement : un morceau de la source, ou sa fin. Un
/// canal ferme sans `End` est une source interrompue : l'objet n'est jamais
/// termine (pas de dernier bloc age).
enum SourceChunk {
    Data(Bytes),
    End,
}

/// Sortie chiffree du fil : decoupee en parties de `PART_SIZE` octets, dont
/// la taille et l'empreinte sont comptees au passage. Une partie n'est
/// allouee qu'avec un credit (`PARTS_IN_FLIGHT` au plus), rendu quand
/// l'envoi de la precedente est fini.
struct PartWriter {
    buf: Vec<u8>,
    parts: mpsc::Sender<Bytes>,
    credits: std::sync::mpsc::Receiver<()>,
    hasher: Sha256,
    size: u64,
}

impl PartWriter {
    fn ship(&mut self) -> io::Result<()> {
        let part = std::mem::take(&mut self.buf);
        self.parts
            .blocking_send(Bytes::from(part))
            .map_err(|_| fixed_error(msg::UPLOAD_FAILED))
    }

    /// Derniere partie (incomplete), puis taille et empreinte.
    fn finish(mut self) -> io::Result<(u64, [u8; 32])> {
        if !self.buf.is_empty() {
            self.ship()?;
        }
        Ok((self.size, self.hasher.finalize().into()))
    }
}

impl Write for PartWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        if self.buf.capacity() == 0 {
            // Credit : une partie precedente envoyee (ou l'envoi arrete).
            self.credits
                .recv()
                .map_err(|_| fixed_error(msg::UPLOAD_FAILED))?;
            self.buf = Vec::with_capacity(PART_SIZE);
        }
        let n = data.len().min(PART_SIZE - self.buf.len());
        self.buf.extend_from_slice(&data[..n]);
        self.hasher.update(&data[..n]);
        self.size += n as u64;
        if self.buf.len() == PART_SIZE {
            self.ship()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Message d'une source en echec, selon sa nature.
fn source_failed(manifest: &Manifest) -> &'static str {
    match manifest.source {
        ManifestSource::Database { .. } => msg::DUMP_FAILED,
        ManifestSource::Volumes { .. } => msg::VOLUME_FAILED,
    }
}

/// Chiffre `manifest` puis `src` pour `recipients` et envoie les parties a
/// `sink`, dans l'ordre. Une source en echec donne `DUMP_FAILED` (base) ou
/// `VOLUME_FAILED` (volumes) ; plus de `MAX_PARTS` parties, `TOO_LARGE`.
pub async fn seal<R: AsyncRead + Unpin + Send>(
    manifest: &Manifest,
    mut src: R,
    recipients: &[age::x25519::Recipient],
    sink: &mut impl PartSink,
) -> Result<Sealed, &'static str> {
    let line = manifest.to_line().map_err(|_| msg::MANIFEST_MISMATCH)?;
    let failed_source = source_failed(manifest);
    if recipients.is_empty() {
        return Err(msg::UPLOAD_FAILED);
    }
    let recipients = recipients.to_vec();

    let (in_tx, mut in_rx) = mpsc::channel::<SourceChunk>(DEPTH);
    let (part_tx, mut part_rx) = mpsc::channel::<Bytes>(1);
    let (credit_tx, credit_rx) = std::sync::mpsc::sync_channel::<()>(PARTS_IN_FLIGHT);
    for _ in 0..PARTS_IN_FLIGHT {
        let _ = credit_tx.try_send(());
    }

    let worker = tokio::task::spawn_blocking(move || -> io::Result<(u64, [u8; 32])> {
        let encryptor =
            age::Encryptor::with_recipients(recipients.iter().map(|r| r as &dyn age::Recipient))
                .map_err(|_| fixed_error(msg::UPLOAD_FAILED))?;
        let out = PartWriter {
            buf: Vec::new(),
            parts: part_tx,
            credits: credit_rx,
            hasher: Sha256::new(),
            size: 0,
        };
        let sealed = encryptor.wrap_output(out)?;
        let mut zstd = zstd::stream::write::Encoder::new(sealed, ZSTD_LEVEL)?;
        zstd.write_all(&line)?;
        loop {
            match in_rx.blocking_recv() {
                Some(SourceChunk::Data(chunk)) => zstd.write_all(&chunk)?,
                Some(SourceChunk::End) => break,
                // Source arretee (echec ou annulation) : objet jamais
                // termine.
                None => return Err(fixed_error(failed_source)),
            }
        }
        let sealed = zstd.finish()?;
        let out = sealed.finish()?;
        out.finish()
    });

    // Source lue par morceaux ; un envoi refuse (fil arrete) n'est pas une
    // erreur de la source : la cause vient du fil ou des envois.
    let pump = async move {
        loop {
            let mut chunk = BytesMut::with_capacity(CHUNK);
            match src.read_buf(&mut chunk).await {
                Ok(0) => {
                    let _ = in_tx.send(SourceChunk::End).await;
                    return Ok(());
                }
                Ok(_) => {
                    if in_tx.send(SourceChunk::Data(chunk.freeze())).await.is_err() {
                        return Ok(());
                    }
                }
                Err(e) => return Err(message_or(&e, failed_source)),
            }
        }
    };
    // Parties envoyees dans l'ordre ; le credit est rendu apres l'envoi. Un
    // echec ferme les canaux : le fil s'arrete, puis la source.
    let uploads = async move {
        let mut parts = Vec::new();
        let mut n: u16 = 0;
        while let Some(bytes) = part_rx.recv().await {
            if n == MAX_PARTS {
                return Err(msg::TOO_LARGE);
            }
            n += 1;
            let etag = sink.put(n, bytes).await?;
            parts.push(PartEtag { part: n, etag });
            let _ = credit_tx.try_send(());
        }
        Ok(parts)
    };
    // Une source en echec ou un envoi en echec arrete aussitot l'autre cote
    // (futur libere, canaux fermes, fil arrete).
    tokio::pin!(pump);
    tokio::pin!(uploads);
    let mut pumped = false;
    let uploaded = loop {
        tokio::select! {
            p = &mut pump, if !pumped => {
                p?;
                pumped = true;
            }
            u = &mut uploads => break u,
        }
    };
    let parts = uploaded?;
    let worked = worker.await;
    let (size, sha256) = worked
        .map_err(|_| msg::UPLOAD_FAILED)?
        .map_err(|e| message_or(&e, msg::UPLOAD_FAILED))?;
    if parts.is_empty() {
        return Err(msg::UPLOAD_FAILED);
    }
    Ok(Sealed {
        size,
        sha256,
        parts,
    })
}

// --- Lecture, dechiffrement et verification ---

/// Chiffre recu (cote fil) : taille et empreinte comptees au passage. Une
/// taille depassee echoue aussitot ; la fin du flux verifie la taille et
/// l'empreinte attendues.
struct CipherIn {
    rx: mpsc::Receiver<Result<Bytes, &'static str>>,
    current: Bytes,
    hasher: Sha256,
    seen: u64,
    size: u64,
    sha256: [u8; 32],
    /// `Some` une fois la fin atteinte : resultat de la verification.
    end: Option<Result<(), &'static str>>,
    /// Octets encore permis a l'en-tete age, tant qu'il n'est pas lu
    /// (`None` ensuite). age fait grandir son tampon d'en-tete sans limite.
    header_left: Option<usize>,
}

/// Octets du chiffre permis avant la fin de l'en-tete age (environ
/// 150 octets par destinataire X25519, plus la lecture anticipee du
/// `BufReader`, 8 Kio). Au-dela : `INTEGRITY_FAILED`.
pub const MAX_HEADER_LEN: usize = 16 * 1024;

impl CipherIn {
    fn read_into(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            if !self.current.is_empty() {
                let mut n = out.len().min(self.current.len());
                if let Some(left) = &mut self.header_left {
                    if *left == 0 {
                        return Err(fixed_error(msg::INTEGRITY_FAILED));
                    }
                    n = n.min(*left);
                    *left -= n;
                }
                out[..n].copy_from_slice(&self.current.split_to(n));
                return Ok(n);
            }
            if let Some(end) = self.end {
                return end.map(|()| 0).map_err(fixed_error);
            }
            match self.rx.blocking_recv() {
                Some(Ok(bytes)) => {
                    self.seen += bytes.len() as u64;
                    if self.seen > self.size {
                        self.end = Some(Err(msg::INTEGRITY_FAILED));
                        continue;
                    }
                    self.hasher.update(&bytes);
                    self.current = bytes;
                }
                Some(Err(m)) => {
                    self.end = Some(Err(m));
                }
                None => {
                    let sha256: [u8; 32] = self.hasher.clone().finalize().into();
                    let ok = self.seen == self.size && sha256 == self.sha256;
                    self.end = Some(if ok {
                        Ok(())
                    } else {
                        Err(msg::INTEGRITY_FAILED)
                    });
                }
            }
        }
    }

    /// Lit le reste du chiffre (donnees qu'age n'a pas demandees) jusqu'a la
    /// fin, puis rend la verification.
    fn drain(&mut self) -> Result<(), &'static str> {
        let mut scratch = [0u8; 4096];
        loop {
            match self.read_into(&mut scratch) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(e) => return Err(message_or(&e, msg::INTEGRITY_FAILED)),
            }
        }
    }
}

/// Partage entre age (qui possede son lecteur) et le fil, qui vide le reste
/// a la fin.
#[derive(Clone)]
struct SharedIn(Arc<Mutex<CipherIn>>);

impl SharedIn {
    /// En-tete age lu : la suite n'est plus limitee.
    fn header_read(&self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .header_left = None;
    }
}

impl Read for SharedIn {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read_into(out)
    }
}

/// Sortie du fil de dechiffrement.
enum Plain {
    Data(Bytes),
    /// Fin du flux, taille et empreinte verifiees.
    End,
    Failed(&'static str),
}

fn decrypt_error(e: &age::DecryptError) -> &'static str {
    match e {
        age::DecryptError::NoMatchingKeys => msg::WRONG_KEY,
        age::DecryptError::Io(io) => message_or(io, msg::INTEGRITY_FAILED),
        _ => msg::INTEGRITY_FAILED,
    }
}

/// Ligne de manifeste : le saut de ligne doit venir dans les
/// `MAX_MANIFEST_LEN` premiers octets du clair. Rend le manifeste et les
/// octets de charge deja lus.
fn read_manifest(plain: &mut impl Read) -> Result<(Manifest, Bytes), &'static str> {
    let mut head = vec![0u8; MAX_MANIFEST_LEN];
    let mut filled = 0;
    loop {
        if let Some(i) = head[..filled].iter().position(|b| *b == b'\n') {
            let manifest = Manifest::parse_line(&head[..=i]).map_err(|_| msg::MANIFEST_MISMATCH)?;
            let rest = Bytes::copy_from_slice(&head[i + 1..filled]);
            return Ok((manifest, rest));
        }
        if filled == head.len() {
            return Err(msg::MANIFEST_MISMATCH);
        }
        match plain.read(&mut head[filled..]) {
            Ok(0) => return Err(msg::MANIFEST_MISMATCH),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(message_or(&e, msg::INTEGRITY_FAILED)),
        }
    }
}

/// Corps du fil de dechiffrement : manifeste rendu par `manifest`, charge
/// par `out`, puis `End` si tout est verifie.
fn decrypt_worker(
    input: SharedIn,
    identity: age::x25519::Identity,
    manifest: oneshot::Sender<Result<Manifest, &'static str>>,
    out: mpsc::Sender<Plain>,
) {
    let opened = (|| {
        // Lecture tamponnee : sans elle, age lit l'en-tete octet par octet et
        // le reanalyse en entier a chaque fois (cout quadratique).
        let decryptor = age::Decryptor::new_buffered(io::BufReader::new(input.clone()))
            .map_err(|e| decrypt_error(&e))?;
        input.header_read();
        if decryptor.is_scrypt() {
            return Err(msg::WRONG_KEY);
        }
        let plain = decryptor
            .decrypt(std::iter::once(&identity as &dyn age::Identity))
            .map_err(|e| decrypt_error(&e))?;
        let mut zstd =
            zstd::stream::read::Decoder::new(plain).map_err(|_| msg::INTEGRITY_FAILED)?;
        zstd.window_log_max(ZSTD_WINDOW_LOG_MAX)
            .map_err(|_| msg::INTEGRITY_FAILED)?;
        let (m, rest) = read_manifest(&mut zstd)?;
        Ok((zstd, m, rest))
    })();
    let (mut zstd, rest) = match opened {
        Ok((zstd, m, rest)) => {
            if manifest.send(Ok(m)).is_err() {
                return;
            }
            (zstd, rest)
        }
        Err(m) => {
            let _ = manifest.send(Err(m));
            return;
        }
    };
    if !rest.is_empty() && out.blocking_send(Plain::Data(rest)).is_err() {
        return;
    }
    let result = loop {
        let mut chunk = vec![0u8; CHUNK];
        match zstd.read(&mut chunk) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                chunk.truncate(n);
                if out.blocking_send(Plain::Data(Bytes::from(chunk))).is_err() {
                    return;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => break Err(message_or(&e, msg::INTEGRITY_FAILED)),
        }
    };
    // Fin du clair (dernier bloc age authentifie) : reste du chiffre lu,
    // taille et empreinte verifiees.
    let result = result.and_then(|()| {
        input
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
    });
    let _ = out.blocking_send(match result {
        Ok(()) => Plain::End,
        Err(m) => Plain::Failed(m),
    });
}

/// Tache arretee quand la valeur est liberee.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Charge d'un objet ouvert (voir [`open`]). Une erreur porte un message
/// fixe ([`failure`]) ; la fin (`Ok(0)`) n'est rendue qu'une fois la taille,
/// l'empreinte et le dernier bloc age verifies.
pub struct Opened {
    rx: mpsc::Receiver<Plain>,
    current: Bytes,
    end: Option<Result<(), &'static str>>,
    _pump: AbortOnDrop,
}

impl Opened {
    /// Vrai si la fin verifiee du flux a ete atteinte.
    pub fn ended(&self) -> bool {
        matches!(self.end, Some(Ok(())))
    }
}

impl AsyncRead for Opened {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if !self.current.is_empty() {
                let n = buf.remaining().min(self.current.len());
                let chunk = self.current.split_to(n);
                buf.put_slice(&chunk);
                return Poll::Ready(Ok(()));
            }
            if let Some(end) = self.end {
                return Poll::Ready(end.map_err(fixed_error));
            }
            match self.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Plain::Data(b))) => self.current = b,
                Poll::Ready(Some(Plain::End)) => self.end = Some(Ok(())),
                Poll::Ready(Some(Plain::Failed(m))) => self.end = Some(Err(m)),
                // Fil arrete sans fin verifiee.
                Poll::Ready(None) => self.end = Some(Err(msg::INTEGRITY_FAILED)),
            }
        }
    }
}

/// Ouvre un objet : dechiffre par `identity`, decompresse, lit le manifeste
/// et rend la charge. `size` et `sha256` (ceux de l'element) sont verifies a
/// la fin du flux ; une taille depassee echoue des qu'elle l'est. Erreurs :
/// `WRONG_KEY`, `INTEGRITY_FAILED`, `MANIFEST_MISMATCH`, ou celle du corps.
pub async fn open<S>(
    body: S,
    identity: &age::x25519::Identity,
    size: u64,
    sha256: [u8; 32],
) -> Result<(Manifest, Opened), &'static str>
where
    S: Stream<Item = Result<Bytes, &'static str>> + Unpin + Send + 'static,
{
    let (cipher_tx, cipher_rx) = mpsc::channel(DEPTH);
    let (plain_tx, plain_rx) = mpsc::channel(DEPTH);
    let (manifest_tx, manifest_rx) = oneshot::channel();
    let pump = tokio::spawn(async move {
        let mut body = body;
        while let Some(item) = body.next().await {
            let stop = item.is_err();
            if cipher_tx.send(item).await.is_err() || stop {
                break;
            }
        }
    });
    let pump = AbortOnDrop(pump);
    let input = SharedIn(Arc::new(Mutex::new(CipherIn {
        rx: cipher_rx,
        current: Bytes::new(),
        hasher: Sha256::new(),
        seen: 0,
        size,
        sha256,
        end: None,
        header_left: Some(MAX_HEADER_LEN),
    })));
    let identity = identity.clone();
    tokio::task::spawn_blocking(move || decrypt_worker(input, identity, manifest_tx, plain_tx));
    let manifest = manifest_rx.await.map_err(|_| msg::INTEGRITY_FAILED)??;
    Ok((
        manifest,
        Opened {
            rx: plain_rx,
            current: Bytes::new(),
            end: None,
            _pump: pump,
        },
    ))
}

/// Lit tout l'objet sans rien ecrire : rend le manifeste si le flux est
/// entier et authentique (taille, empreinte, dernier bloc age).
pub async fn verify<S>(
    body: S,
    identity: &age::x25519::Identity,
    size: u64,
    sha256: [u8; 32],
) -> Result<Manifest, &'static str>
where
    S: Stream<Item = Result<Bytes, &'static str>> + Unpin + Send + 'static,
{
    let (manifest, mut data) = open(body, identity, size, sha256).await?;
    tokio::io::copy(&mut data, &mut tokio::io::sink())
        .await
        .map_err(|e| message_or(&e, msg::INTEGRITY_FAILED))?;
    Ok(manifest)
}
