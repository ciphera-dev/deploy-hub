//! Sauvegardes et restaurations du noeud (tranche 4). Un seul travail tourne
//! a la fois, hors de la boucle de reception.
//!
//! Une sauvegarde lit sa source ([`Sources::open`] : dump d'une base ou
//! archive des volumes), la chiffre, puis l'envoie par parties
//! ([`pipeline::seal`], [`transfer::PresignedSink`]).
//!
//! Une restauration lit l'objet deux fois (D9) :
//! 1. une verification complete, qui ne touche a rien ;
//! 2. l'application ([`Sources::apply`]), sur une nouvelle URL demandee par
//!    `RestoreUrlWanted`.
//!
//! Chaque lecture porte `If-Match`. Les rapports ne portent que des messages
//! fixes (`backup_messages`).

pub mod pipeline;
pub mod transfer;

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use proto::{
    AgentToControl, Applied, BackupOutcome, BackupSource, BackupSpec, ControlToAgent, PresignedUrl,
    RestoreSpec, RunPhase, backup_messages as msg,
};
use shared::backups::{FORMAT, Manifest, ManifestSource, version_at_least};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use self::pipeline::Opened;
use self::transfer::{Body, PartUrls, PresignedSink, Uploader};

/// Intervalle minimal entre deux `RunProgress`.
pub const PROGRESS_EVERY: Duration = Duration::from_secs(10);
/// Nombre de lectures d'un objet par passe : une URL expiree est remplacee.
const FETCH_TRIES: u32 = 3;

/// Donnees d'une source (dump, archive), ou donnees a appliquer a une cible.
pub type SourceRead = Pin<Box<dyn AsyncRead + Send>>;

/// Sources et cibles du noeud : les bases (B06) et les volumes des
/// environnements (B07).
pub trait Sources: Send + Sync + 'static {
    /// Rend le contenu a sauvegarder et sa description (moteur et version,
    /// ou volumes). Une lecture en echec doit finir par une erreur, jamais
    /// par une fin normale. Une erreur est un message fixe
    /// (`UNKNOWN_SOURCE`, `DATABASE_NOT_READY`…).
    fn open(
        &self,
        spec: &BackupSpec,
    ) -> impl Future<Output = Result<(ManifestSource, SourceRead), &'static str>> + Send;

    /// Applique `data` (deja verifie, puis relu) a la cible. `data` doit
    /// etre lu jusqu'au bout : sans cela, l'integrite de la fin n'est pas
    /// verifiee. Une erreur donne l'etat de la cible.
    fn apply(
        &self,
        spec: &RestoreSpec,
        manifest: &Manifest,
        data: SourceRead,
    ) -> impl Future<Output = Result<(), Applied>> + Send;
}

/// Aucune source prise en charge (avant B06 et B07) : chaque travail echoue
/// avec un message fixe.
pub struct Unavailable;

impl Sources for Unavailable {
    async fn open(&self, _: &BackupSpec) -> Result<(ManifestSource, SourceRead), &'static str> {
        Err(msg::UNKNOWN_SOURCE)
    }

    async fn apply(&self, _: &RestoreSpec, _: &Manifest, _: SourceRead) -> Result<(), Applied> {
        Err(Applied::NotStarted)
    }
}

/// Manifeste d'une sauvegarde de `source`, nommee `name`, creee maintenant.
pub fn manifest_for(source: ManifestSource, name: &str) -> Manifest {
    let created_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    Manifest {
        format: FORMAT.to_string(),
        source,
        source_name: name.to_string(),
        created_at,
        ciphera_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// Vrai si le manifeste (une donnee lue sur le stockage) correspond a la
/// restauration. Il faut le meme nom d'origine et la meme nature de source.
/// Pour une base, il faut aussi le meme moteur, dans une version que la
/// cible sait lire (`version_at_least`).
pub fn manifest_matches(spec: &RestoreSpec, manifest: &Manifest) -> bool {
    if manifest.source_name != spec.source_name {
        return false;
    }
    match (&spec.target, &spec.expected, &manifest.source) {
        (
            BackupSource::Database { .. },
            Some((engine, target_version)),
            ManifestSource::Database {
                engine: source_engine,
                version,
            },
        ) => engine == source_engine && version_at_least(*engine, target_version, version),
        (BackupSource::Environment { .. }, None, ManifestSource::Volumes { .. }) => true,
        _ => false,
    }
}

/// Refus explicite d'un ordre de sauvegarde ou de restauration hors limites.
/// L'ordre n'est jamais execute. Sans cette reponse, le plan de controle
/// l'attendrait.
pub fn refusal(order: &ControlToAgent) -> Option<AgentToControl> {
    if order.validate().is_ok() {
        return None;
    }
    match order {
        ControlToAgent::StartBackup(spec) => Some(AgentToControl::BackupFinished {
            run_id: spec.run_id,
            outcome: BackupOutcome::Failed {
                message: msg::INVALID_ORDER.to_string(),
            },
        }),
        ControlToAgent::StartRestore(spec) => Some(AgentToControl::RestoreFinished {
            run_id: spec.run_id,
            applied: Applied::NotStarted,
            message: Some(msg::INVALID_ORDER.to_string()),
        }),
        _ => None,
    }
}

/// Resultat de [`Backups::claim`].
enum Claim {
    Started(watch::Receiver<bool>),
    /// Un autre travail tourne : reponse `BUSY`.
    Busy,
    /// Ce travail tourne deja (ordre renvoye) : ignore sans reponse, son
    /// rapport viendra a la fin.
    Duplicate,
}

/// Travail en cours.
struct Running {
    run_id: Uuid,
    cancel: watch::Sender<bool>,
    part_urls: Option<mpsc::Sender<PartUrls>>,
    restore_urls: Option<mpsc::Sender<PresignedUrl>>,
}

/// Travaux de sauvegarde et de restauration du noeud, un a la fois.
pub struct Backups<X: Sources> {
    sources: Arc<X>,
    current: Arc<Mutex<Option<Running>>>,
    uploader: fn(bool) -> Uploader,
}

impl<X: Sources> Backups<X> {
    pub fn new(sources: Arc<X>) -> Self {
        Self {
            sources,
            current: Arc::new(Mutex::new(None)),
            uploader: Uploader::new,
        }
    }

    /// Tests seulement : client des URL presignees qui admet le faux serveur
    /// de la boucle locale.
    #[cfg(test)]
    fn with_uploader(mut self, uploader: fn(bool) -> Uploader) -> Self {
        self.uploader = uploader;
        self
    }

    /// Inscrit un travail.
    fn claim(
        &self,
        run_id: Uuid,
        part_urls: Option<mpsc::Sender<PartUrls>>,
        restore_urls: Option<mpsc::Sender<PresignedUrl>>,
    ) -> Claim {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = current.as_ref() {
            return if running.run_id == run_id {
                Claim::Duplicate
            } else {
                Claim::Busy
            };
        }
        let (cancel, cancelled) = watch::channel(false);
        *current = Some(Running {
            run_id,
            cancel,
            part_urls,
            restore_urls,
        });
        Claim::Started(cancelled)
    }

    /// Fin de la session avec le plan de controle : le travail en cours est
    /// annule (son rapport porte `CANCELLED` et part a la session suivante)
    /// et son emplacement est libere tout de suite, pour que le premier
    /// ordre de la nouvelle session ne recoive pas `BUSY`.
    pub fn cancel_current(&self) {
        let running = self
            .current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(running) = running {
            tracing::info!("travail {} annule : fin de session", running.run_id);
            // La valeur reste lisible apres la liberation de l'emetteur.
            let _ = running.cancel.send(true);
        }
    }

    /// Lance une sauvegarde. Si un travail tourne deja, repond aussitot
    /// `BUSY`.
    pub fn start_backup(&self, spec: BackupSpec, outbox: mpsc::Sender<AgentToControl>) {
        let run_id = spec.run_id;
        let (urls_tx, urls_rx) = mpsc::channel(8);
        let cancelled = match self.claim(run_id, Some(urls_tx), None) {
            Claim::Started(cancelled) => cancelled,
            Claim::Duplicate => {
                tracing::info!("sauvegarde {run_id} : ordre en double ignore");
                return;
            }
            Claim::Busy => {
                tracing::info!("sauvegarde {run_id} refusee : un travail est en cours");
                tokio::spawn(async move {
                    let _ = outbox
                        .send(AgentToControl::BackupFinished {
                            run_id,
                            outcome: BackupOutcome::Failed {
                                message: msg::BUSY.to_string(),
                            },
                        })
                        .await;
                });
                return;
            }
        };
        let sources = self.sources.clone();
        let current = self.current.clone();
        let uploader = (self.uploader)(spec.allow_private);
        tokio::spawn(async move {
            tracing::info!("sauvegarde {run_id} : debut");
            let bytes = Arc::new(AtomicU64::new(0));
            let _progress = progress(run_id, RunPhase::Backup, bytes.clone(), outbox.clone());
            let work = backup(&*sources, &spec, uploader, &outbox, urls_rx, bytes);
            let outcome = tokio::select! {
                r = work => match r {
                    Ok(sealed) => BackupOutcome::Uploaded {
                        size: sealed.size,
                        sha256: sealed.sha256,
                        parts: sealed.parts,
                    },
                    Err(m) => BackupOutcome::Failed { message: m.to_string() },
                },
                () = cancelled_signal(cancelled) => BackupOutcome::Failed {
                    message: msg::CANCELLED.to_string(),
                },
            };
            match &outcome {
                BackupOutcome::Uploaded { parts, .. } => {
                    tracing::info!("sauvegarde {run_id} : envoyee ({} parties)", parts.len())
                }
                BackupOutcome::Failed { message } => {
                    tracing::warn!("sauvegarde {run_id} : echec : {message}")
                }
            }
            release(&current, run_id);
            let _ = outbox
                .send(AgentToControl::BackupFinished { run_id, outcome })
                .await;
        });
    }

    /// URL des parties recues pour le travail `run_id`. Elles sont ignorees
    /// si ce travail ne tourne pas.
    pub fn part_urls(&self, run_id: Uuid, first_part: u16, urls: Vec<PresignedUrl>) {
        let current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(Running {
            run_id: id,
            part_urls: Some(tx),
            ..
        }) = current.as_ref()
            && *id == run_id
        {
            let _ = tx.try_send((first_part, urls));
        }
    }

    /// Nouvelle URL de lecture pour la restauration `run_id`
    /// (`ControlToAgent::RestoreUrl`).
    pub fn restore_url(&self, run_id: Uuid, url: PresignedUrl) {
        let current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(Running {
            run_id: id,
            restore_urls: Some(tx),
            ..
        }) = current.as_ref()
            && *id == run_id
        {
            let _ = tx.try_send(url);
        }
    }

    /// Lance une restauration. Si un travail tourne deja, repond aussitot
    /// `BUSY`.
    pub fn start_restore(&self, spec: RestoreSpec, outbox: mpsc::Sender<AgentToControl>) {
        let run_id = spec.run_id;
        let (url_tx, url_rx) = mpsc::channel(4);
        let cancelled = match self.claim(run_id, None, Some(url_tx)) {
            Claim::Started(cancelled) => cancelled,
            Claim::Duplicate => {
                tracing::info!("restauration {run_id} : ordre en double ignore");
                return;
            }
            Claim::Busy => {
                tracing::info!("restauration {run_id} refusee : un travail est en cours");
                tokio::spawn(async move {
                    let _ = outbox
                        .send(AgentToControl::RestoreFinished {
                            run_id,
                            applied: Applied::NotStarted,
                            message: Some(msg::BUSY.to_string()),
                        })
                        .await;
                });
                return;
            }
        };
        let sources = self.sources.clone();
        let current = self.current.clone();
        let uploader = (self.uploader)(spec.allow_private);
        tokio::spawn(async move {
            tracing::info!("restauration {run_id} : debut");
            let applying = Arc::new(AtomicBool::new(false));
            let work = restore(
                &*sources,
                &spec,
                uploader,
                &outbox,
                url_rx,
                applying.clone(),
            );
            let (applied, message) = tokio::select! {
                r = work => r,
                () = cancelled_signal(cancelled) => {
                    let applied = if applying.load(Ordering::Relaxed) {
                        Applied::Partial
                    } else {
                        Applied::NotStarted
                    };
                    (applied, Some(msg::CANCELLED))
                }
            };
            match message {
                None => tracing::info!("restauration {run_id} : appliquee"),
                Some(m) => tracing::warn!("restauration {run_id} : echec ({applied:?}) : {m}"),
            }
            release(&current, run_id);
            let _ = outbox
                .send(AgentToControl::RestoreFinished {
                    run_id,
                    applied,
                    message: message.map(str::to_string),
                })
                .await;
        });
    }

    /// Annule le travail `run_id` s'il tourne. Le rapport porte
    /// `CANCELLED`.
    pub fn cancel(&self, run_id: Uuid) {
        let current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = current.as_ref()
            && running.run_id == run_id
        {
            let _ = running.cancel.send(true);
        }
    }
}

/// Libere l'emplacement du travail `run_id`. C'est fait avant son rapport,
/// pour que l'ordre suivant du plan de controle ne recoive pas `BUSY`.
fn release(current: &Mutex<Option<Running>>, run_id: Uuid) {
    let mut current = current.lock().unwrap_or_else(PoisonError::into_inner);
    if current.as_ref().is_some_and(|r| r.run_id == run_id) {
        *current = None;
    }
}

/// Se termine a l'annulation. Ne se termine jamais si l'emetteur disparait
/// sans annuler.
async fn cancelled_signal(mut cancelled: watch::Receiver<bool>) {
    if cancelled.wait_for(|c| *c).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Tache arretee quand la valeur est liberee.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Envoie `RunProgress` quand le compte avance, au plus une fois toutes les
/// `PROGRESS_EVERY`.
fn progress(
    run_id: Uuid,
    phase: RunPhase,
    bytes: Arc<AtomicU64>,
    outbox: mpsc::Sender<AgentToControl>,
) -> AbortOnDrop {
    AbortOnDrop(tokio::spawn(async move {
        let mut every = tokio::time::interval(PROGRESS_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        every.tick().await;
        let mut last = 0;
        loop {
            every.tick().await;
            let now = bytes.load(Ordering::Relaxed);
            if now != last {
                last = now;
                let _ = outbox.try_send(AgentToControl::RunProgress {
                    run_id,
                    phase,
                    bytes: now,
                });
            }
        }
    }))
}

/// Destination qui compte les octets chiffres envoyes.
struct Counted<'a, S> {
    inner: S,
    bytes: &'a AtomicU64,
}

impl<S: pipeline::PartSink> pipeline::PartSink for Counted<'_, S> {
    async fn put(&mut self, part: u16, bytes: bytes::Bytes) -> Result<String, &'static str> {
        let len = bytes.len() as u64;
        let etag = self.inner.put(part, bytes).await?;
        self.bytes.fetch_add(len, Ordering::Relaxed);
        Ok(etag)
    }
}

async fn backup<X: Sources>(
    sources: &X,
    spec: &BackupSpec,
    uploader: Uploader,
    outbox: &mpsc::Sender<AgentToControl>,
    urls: mpsc::Receiver<PartUrls>,
    bytes: Arc<AtomicU64>,
) -> Result<pipeline::Sealed, &'static str> {
    // Erreur d'age jamais formatee.
    let recipients = spec
        .recipients
        .iter()
        .map(|r| r.parse::<age::x25519::Recipient>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| msg::INVALID_ORDER)?;
    let (source, data) = sources.open(spec).await?;
    let manifest = manifest_for(source, &spec.source_name);
    let mut sink = Counted {
        inner: PresignedSink::new(
            spec.run_id,
            spec.allow_private,
            outbox.clone(),
            urls,
            uploader,
        ),
        bytes: &bytes,
    };
    pipeline::seal(&manifest, data, &recipients, &mut sink).await
}

/// Demande une nouvelle URL de lecture (`RestoreUrlWanted`). La demande
/// repart apres `URL_WAIT` sans reponse.
async fn restore_url_wanted(
    spec: &RestoreSpec,
    outbox: &mpsc::Sender<AgentToControl>,
    urls: &mut mpsc::Receiver<PresignedUrl>,
) -> Result<PresignedUrl, &'static str> {
    // Les URL plus anciennes (reponse en double) ne sont jamais reprises.
    while urls.try_recv().is_ok() {}
    for _ in 0..transfer::URL_REQUESTS {
        outbox
            .send(AgentToControl::RestoreUrlWanted {
                run_id: spec.run_id,
            })
            .await
            .map_err(|_| msg::INTERRUPTED)?;
        match tokio::time::timeout(transfer::URL_WAIT, urls.recv()).await {
            Ok(Some(url)) if url.checked(spec.allow_private).is_ok() => return Ok(url),
            Ok(Some(_)) => return Err(msg::ENDPOINT_REFUSED),
            Ok(None) => return Err(msg::CANCELLED),
            Err(_) => {}
        }
    }
    Err(msg::URL_EXPIRED)
}

/// Rend le corps de l'objet, dont les octets sont comptes dans `bytes`. La
/// lecture part de `first` (l'URL de l'ordre), sinon d'une nouvelle URL.
/// Une URL expiree est remplacee.
async fn fetch(
    uploader: &Uploader,
    mut first: Option<PresignedUrl>,
    spec: &RestoreSpec,
    outbox: &mpsc::Sender<AgentToControl>,
    urls: &mut mpsc::Receiver<PresignedUrl>,
    bytes: Arc<AtomicU64>,
) -> Result<Body, &'static str> {
    for _ in 0..FETCH_TRIES {
        let url = match first.take() {
            Some(url) => url,
            None => restore_url_wanted(spec, outbox, urls).await?,
        };
        match uploader.download(&url, &spec.etag, spec.size).await {
            Ok(body) => {
                bytes.store(0, Ordering::Relaxed);
                let counted = body.inspect(move |chunk| {
                    if let Ok(chunk) = chunk {
                        bytes.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                    }
                });
                return Ok(Box::pin(counted));
            }
            Err(m) if m == msg::URL_EXPIRED => {}
            Err(m) => return Err(m),
        }
    }
    Err(msg::URL_EXPIRED)
}

/// Charge relue pendant l'application. Garde le premier message d'echec et
/// note si la fin verifiee du flux a ete atteinte.
struct Watched {
    inner: Opened,
    failure: Arc<Mutex<Option<&'static str>>>,
    ended: Arc<AtomicBool>,
}

impl AsyncRead for Watched {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        match &polled {
            Poll::Ready(Err(e)) => {
                let m = pipeline::failure(e).unwrap_or(msg::INTEGRITY_FAILED);
                self.failure
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert(m);
            }
            Poll::Ready(Ok(())) if buf.filled().len() == before && self.inner.ended() => {
                self.ended.store(true, Ordering::Relaxed);
            }
            _ => {}
        }
        polled
    }
}

async fn restore<X: Sources>(
    sources: &X,
    spec: &RestoreSpec,
    uploader: Uploader,
    outbox: &mpsc::Sender<AgentToControl>,
    mut urls: mpsc::Receiver<PresignedUrl>,
    applying: Arc<AtomicBool>,
) -> (Applied, Option<&'static str>) {
    let not_started = |m| (Applied::NotStarted, Some(m));
    // Erreur d'age jamais formatee (elle pourrait citer son entree).
    let Ok(identity) = spec.identity.expose().parse::<age::x25519::Identity>() else {
        return not_started(msg::WRONG_KEY);
    };
    let bytes = Arc::new(AtomicU64::new(0));

    // Passe 1 : verification complete, qui ne touche a rien.
    let manifest = {
        let _progress = progress(spec.run_id, RunPhase::Verify, bytes.clone(), outbox.clone());
        let body = match fetch(
            &uploader,
            Some(spec.url.clone()),
            spec,
            outbox,
            &mut urls,
            bytes.clone(),
        )
        .await
        {
            Ok(body) => body,
            Err(m) => return not_started(m),
        };
        match pipeline::verify(body, &identity, spec.size, spec.sha256).await {
            Ok(m) => m,
            Err(m) => return not_started(m),
        }
    };
    if !manifest_matches(spec, &manifest) {
        return not_started(msg::MANIFEST_MISMATCH);
    }

    // Passe 2 : nouvelle URL, meme objet (`If-Match`), puis application.
    let _progress = progress(
        spec.run_id,
        RunPhase::Restore,
        bytes.clone(),
        outbox.clone(),
    );
    let body = match fetch(&uploader, None, spec, outbox, &mut urls, bytes).await {
        Ok(body) => body,
        Err(m) => return not_started(m),
    };
    let (again, data) = match pipeline::open(body, &identity, spec.size, spec.sha256).await {
        Ok(opened) => opened,
        Err(m) => return not_started(m),
    };
    if again != manifest {
        return not_started(msg::MANIFEST_MISMATCH);
    }
    let failure = Arc::new(Mutex::new(None));
    let ended = Arc::new(AtomicBool::new(false));
    let watched = Watched {
        inner: data,
        failure: failure.clone(),
        ended: ended.clone(),
    };
    applying.store(true, Ordering::Relaxed);
    let applied = sources.apply(spec, &manifest, Box::pin(watched)).await;
    let failure = *failure.lock().unwrap_or_else(PoisonError::into_inner);
    match applied {
        Ok(()) if ended.load(Ordering::Relaxed) => (Applied::Done, None),
        // Fin jamais atteinte : l'integrite de la fin n'est pas verifiee.
        Ok(()) => (
            Applied::Partial,
            Some(failure.unwrap_or(msg::INTEGRITY_FAILED)),
        ),
        Err(applied) => {
            let default = match applied {
                Applied::Partial => msg::RESTORE_PARTIAL,
                _ => msg::RESTORE_FAILED,
            };
            (applied, Some(failure.unwrap_or(default)))
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use proto::EnvValue;
    use sha2::{Digest, Sha256};
    use shared::databases::Engine;
    use shared::ids::{DatabaseId, EnvironmentId, ProjectId};
    use tokio::io::AsyncReadExt;

    use super::transfer::tests::{Reply, fake_server, marker, url};
    use super::*;

    /// Parties gardees en memoire.
    #[derive(Default)]
    struct Memory(Vec<Bytes>);

    impl pipeline::PartSink for Memory {
        async fn put(&mut self, part: u16, bytes: Bytes) -> Result<String, &'static str> {
            assert_eq!(usize::from(part), self.0.len() + 1);
            self.0.push(bytes);
            Ok(format!("\"{part}\""))
        }
    }

    /// Cible qui lit tout et garde ce qu'elle a lu.
    #[derive(Default)]
    struct Target(Mutex<Option<Vec<u8>>>);

    impl Sources for Target {
        async fn open(&self, _: &BackupSpec) -> Result<(ManifestSource, SourceRead), &'static str> {
            Err(msg::UNKNOWN_SOURCE)
        }

        async fn apply(
            &self,
            _: &RestoreSpec,
            _: &Manifest,
            mut data: SourceRead,
        ) -> Result<(), Applied> {
            let mut all = Vec::new();
            data.read_to_end(&mut all)
                .await
                .map_err(|_| Applied::Partial)?;
            *self.0.lock().unwrap() = Some(all);
            Ok(())
        }
    }

    fn database_manifest(name: &str) -> Manifest {
        manifest_for(
            ManifestSource::Database {
                engine: Engine::Postgresql,
                version: Engine::Postgresql.versions()[0].version.to_string(),
            },
            name,
        )
    }

    fn restore_spec(
        addr: std::net::SocketAddr,
        identity: &age::x25519::Identity,
        object: &[u8],
    ) -> RestoreSpec {
        use age::secrecy::ExposeSecret;
        RestoreSpec {
            run_id: Uuid::new_v4(),
            target: BackupSource::Database {
                database_id: DatabaseId::from(Uuid::new_v4()),
            },
            expected: Some((
                Engine::Postgresql,
                Engine::Postgresql.versions()[0].version.to_string(),
            )),
            source_name: "app".to_string(),
            url: url(addr, "/objet", &marker()),
            etag: "\"objet\"".to_string(),
            identity: EnvValue::new(identity.to_string().expose_secret().to_string()),
            size: object.len() as u64,
            sha256: Sha256::digest(object).into(),
            allow_private: true,
        }
    }

    /// Chemin d'une URL de test (sans la requete).
    fn path(u: &PresignedUrl) -> String {
        let checked = u.checked(true).unwrap();
        let no_query = checked.as_str().split('?').next().unwrap();
        no_query.rsplit('/').next().unwrap().to_string()
    }

    async fn sealed_object(identity: &age::x25519::Identity, payload: &[u8]) -> Vec<u8> {
        let mut memory = Memory::default();
        pipeline::seal(
            &database_manifest("app"),
            payload,
            &[identity.to_public()],
            &mut memory,
        )
        .await
        .unwrap();
        memory.0.concat()
    }

    #[tokio::test]
    async fn restore_pass_2_asks_a_new_url_and_sends_if_match() {
        let identity = age::x25519::Identity::generate();
        let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let object = sealed_object(&identity, &payload).await;
        let served = object.clone();
        let (addr, seen) = fake_server(move |s, _| match s.header("if-match") {
            Some("\"objet\"") => Reply::status(200).body(served.clone()),
            _ => Reply::status(412),
        })
        .await;
        let spec = restore_spec(addr, &identity, &object);
        let first = spec.url.clone();
        let run_id = spec.run_id;
        let target = Arc::new(Target::default());
        let backups =
            Arc::new(Backups::new(target.clone()).with_uploader(Uploader::allowing_loopback));
        let (outbox, mut out) = mpsc::channel(16);
        backups.start_restore(spec, outbox);
        // Passe 2 : une nouvelle URL est demandee.
        let second = loop {
            match out.recv().await.unwrap() {
                AgentToControl::RestoreUrlWanted { run_id: id } => {
                    assert_eq!(id, run_id);
                    let second = url(addr, "/objet-2", &marker());
                    backups.restore_url(run_id, second.clone());
                    break second;
                }
                AgentToControl::RunProgress { .. } => {}
                other => panic!("message inattendu : {other:?}"),
            }
        };
        let finished = loop {
            match out.recv().await.unwrap() {
                AgentToControl::RunProgress { .. } => {}
                other => break other,
            }
        };
        assert_eq!(
            finished,
            AgentToControl::RestoreFinished {
                run_id,
                applied: Applied::Done,
                message: None,
            }
        );
        assert_eq!(target.0.lock().unwrap().as_deref(), Some(&payload[..]));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(
            seen.iter()
                .all(|s| s.header("if-match") == Some("\"objet\""))
        );
        assert!(seen[0].target.starts_with(&format!("/{}?", path(&first))));
        assert!(seen[1].target.starts_with(&format!("/{}?", path(&second))));
    }

    /// Cible qui lit quelques octets, signale le debut de l'application,
    /// puis attend sans fin.
    #[derive(Default)]
    struct Stalls(tokio::sync::Notify);

    impl Sources for Stalls {
        async fn open(&self, _: &BackupSpec) -> Result<(ManifestSource, SourceRead), &'static str> {
            Err(msg::UNKNOWN_SOURCE)
        }

        async fn apply(
            &self,
            _: &RestoreSpec,
            _: &Manifest,
            mut data: SourceRead,
        ) -> Result<(), Applied> {
            let mut some = [0u8; 16];
            data.read_exact(&mut some)
                .await
                .map_err(|_| Applied::Partial)?;
            self.0.notify_one();
            std::future::pending().await
        }
    }

    /// Cible qui lit 16 octets puis rend `Ok` sans aller au bout.
    struct StopsEarly;

    impl Sources for StopsEarly {
        async fn open(&self, _: &BackupSpec) -> Result<(ManifestSource, SourceRead), &'static str> {
            Err(msg::UNKNOWN_SOURCE)
        }

        async fn apply(
            &self,
            _: &RestoreSpec,
            _: &Manifest,
            mut data: SourceRead,
        ) -> Result<(), Applied> {
            let mut some = [0u8; 16];
            data.read_exact(&mut some)
                .await
                .map_err(|_| Applied::Partial)?;
            Ok(())
        }
    }

    /// Lance une restauration d'un objet valide vers `sources` et repond a
    /// la demande d'URL de la passe 2. Rend les travaux, le canal des
    /// rapports et le `run_id`.
    async fn restore_into<X: Sources + Send + Sync + 'static>(
        sources: Arc<X>,
    ) -> (Arc<Backups<X>>, mpsc::Receiver<AgentToControl>, Uuid) {
        let identity = age::x25519::Identity::generate();
        let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let object = sealed_object(&identity, &payload).await;
        let served = object.clone();
        let (addr, _) = fake_server(move |_, _| Reply::status(200).body(served.clone())).await;
        let spec = restore_spec(addr, &identity, &object);
        let run_id = spec.run_id;
        let backups = Arc::new(Backups::new(sources).with_uploader(Uploader::allowing_loopback));
        let (outbox, mut out) = mpsc::channel(16);
        backups.start_restore(spec, outbox);
        loop {
            match out.recv().await.unwrap() {
                AgentToControl::RestoreUrlWanted { .. } => {
                    backups.restore_url(run_id, url(addr, "/objet-2", &marker()));
                    break;
                }
                AgentToControl::RunProgress { .. } => {}
                other => panic!("message inattendu : {other:?}"),
            }
        }
        (backups, out, run_id)
    }

    async fn restore_report(out: &mut mpsc::Receiver<AgentToControl>) -> AgentToControl {
        loop {
            match tokio::time::timeout(Duration::from_secs(10), out.recv())
                .await
                .expect("rapport attendu")
                .unwrap()
            {
                AgentToControl::RunProgress { .. } => {}
                other => return other,
            }
        }
    }

    #[tokio::test]
    async fn cancel_during_apply_is_partial() {
        let target = Arc::new(Stalls::default());
        let (backups, mut out, run_id) = restore_into(target.clone()).await;
        tokio::time::timeout(Duration::from_secs(10), target.0.notified())
            .await
            .expect("application commencee");
        backups.cancel(run_id);
        assert_eq!(
            restore_report(&mut out).await,
            AgentToControl::RestoreFinished {
                run_id,
                applied: Applied::Partial,
                message: Some(msg::CANCELLED.to_string()),
            }
        );
    }

    #[tokio::test]
    async fn apply_stopping_early_is_partial_and_unverified() {
        let (_backups, mut out, run_id) = restore_into(Arc::new(StopsEarly)).await;
        assert_eq!(
            restore_report(&mut out).await,
            AgentToControl::RestoreFinished {
                run_id,
                applied: Applied::Partial,
                message: Some(msg::INTEGRITY_FAILED.to_string()),
            }
        );
    }

    #[tokio::test]
    async fn replaced_object_is_refused_before_apply() {
        let identity = age::x25519::Identity::generate();
        let object = sealed_object(&identity, b"donnees").await;
        let served = object.clone();
        // La premiere lecture est servie, puis l'objet est remplace : 412 sur
        // If-Match.
        let (addr, _) = fake_server(move |_, rank| {
            if rank == 0 {
                Reply::status(200).body(served.clone())
            } else {
                Reply::status(412)
            }
        })
        .await;
        let spec = restore_spec(addr, &identity, &object);
        let run_id = spec.run_id;
        let target = Arc::new(Target::default());
        let backups =
            Arc::new(Backups::new(target.clone()).with_uploader(Uploader::allowing_loopback));
        let (outbox, mut out) = mpsc::channel(16);
        backups.start_restore(spec, outbox);
        let finished = loop {
            match out.recv().await.unwrap() {
                AgentToControl::RestoreUrlWanted { .. } => {
                    backups.restore_url(run_id, url(addr, "/objet", &marker()))
                }
                AgentToControl::RunProgress { .. } => {}
                other => break other,
            }
        };
        assert_eq!(
            finished,
            AgentToControl::RestoreFinished {
                run_id,
                applied: Applied::NotStarted,
                message: Some(msg::INTEGRITY_FAILED.to_string()),
            }
        );
        assert!(target.0.lock().unwrap().is_none());
    }

    #[test]
    fn manifest_must_match_the_restore() {
        let identity = age::x25519::Identity::generate();
        let spec = restore_spec("127.0.0.1:9".parse().unwrap(), &identity, b"x");
        assert!(manifest_matches(&spec, &database_manifest("app")));
        assert!(!manifest_matches(&spec, &database_manifest("autre")));
        let volumes = manifest_for(
            ManifestSource::Volumes {
                names: vec!["v".to_string()],
            },
            "app",
        );
        assert!(!manifest_matches(&spec, &volumes));
        let mut mysql = database_manifest("app");
        mysql.source = ManifestSource::Database {
            engine: Engine::Mysql,
            version: Engine::Mysql.versions()[0].version.to_string(),
        };
        assert!(!manifest_matches(&spec, &mysql));
        let env = RestoreSpec {
            target: BackupSource::Environment {
                project_id: ProjectId::from(Uuid::new_v4()),
                environment_id: EnvironmentId::from(Uuid::new_v4()),
                quiesce: false,
            },
            expected: None,
            ..spec
        };
        assert!(manifest_matches(&env, &volumes));
        assert!(!manifest_matches(&env, &database_manifest("app")));
    }

    #[test]
    fn invalid_backup_and_restore_orders_are_answered() {
        let identity = age::x25519::Identity::generate();
        let mut spec = restore_spec("127.0.0.1:9".parse().unwrap(), &identity, b"x");
        spec.etag = String::new();
        let run_id = spec.run_id;
        let order = ControlToAgent::StartRestore(spec);
        assert!(crate::transport::answered_when_invalid(&order));
        assert_eq!(
            refusal(&order),
            Some(AgentToControl::RestoreFinished {
                run_id,
                applied: Applied::NotStarted,
                message: Some(msg::INVALID_ORDER.to_string()),
            })
        );
        let backup = ControlToAgent::StartBackup(BackupSpec {
            run_id,
            source: BackupSource::Database {
                database_id: DatabaseId::from(Uuid::new_v4()),
            },
            source_name: "app".to_string(),
            recipients: Vec::new(),
            allow_private: false,
        });
        assert!(crate::transport::answered_when_invalid(&backup));
        assert!(matches!(
            refusal(&backup),
            Some(AgentToControl::BackupFinished {
                outcome: BackupOutcome::Failed { .. },
                ..
            })
        ));
    }
}
