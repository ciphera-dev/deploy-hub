//! Envoi et lecture des objets par URL presignees (D1, D2, D14). L'agent ne
//! voit jamais les identifiants S3 : chaque URL vaut pour une partie ou un
//! objet precis, pour une duree courte, et porte sa signature dans la
//! requete. Elle n'est donc jamais journalisee, ni formatee dans une erreur
//! (`reqwest::Error` contient l'URL : jamais affichee, convertie en message
//! fixe).
//!
//! Chaque requete resout l'hote, refuse si une seule des adresses echoue a
//! la garde (`shared::backups::ip_allowed` ; en `http`, toutes doivent etre
//! privees), puis epingle les adresses verifiees. Aucune redirection, aucun
//! proxy (`HTTPS_PROXY` de l'environnement ignore), racines `webpki-roots`,
//! fournisseur TLS commun.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use proto::{AgentToControl, MAX_ETAG_LEN, PresignedUrl, backup_messages as msg};
use shared::backups::{MAX_PARTS, ip_allowed};
use tokio::sync::mpsc;
use tokio::time::Instant;
use uuid::Uuid;

use super::pipeline::PartSink;

/// Delai d'etablissement d'une connexion.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Delai d'envoi d'une partie (32 Mio).
pub const PART_TIMEOUT: Duration = Duration::from_secs(120);
/// Lecture d'un objet : echec apres ce delai sans octet recu.
pub const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// URL demandees et sans reponse : redemandees apres ce delai (les rapports
/// passent par un canal qui peut en perdre).
pub const URL_WAIT: Duration = Duration::from_secs(60);
/// URL de parties d'avance au plus : S3 ne controle l'expiration (15 min)
/// qu'au debut d'une requete.
pub const URLS_AHEAD: u16 = 2;
/// Essais d'envoi d'une partie.
pub const PART_TRIES: u32 = 3;
/// Demandes d'URL sans reponse avant d'abandonner (`URL_EXPIRED`).
pub const URL_REQUESTS: u32 = 10;

/// Corps d'un objet lu : morceaux, ou message fixe.
pub type Body = Pin<Box<dyn Stream<Item = Result<Bytes, &'static str>> + Send>>;

/// Adresses admises pour une requete : toutes passent la garde, et en
/// `http` (reseau prive seulement), toutes sont privees. Une seule adresse
/// refusee suffit a refuser (D2).
fn addresses_admitted(ips: &[IpAddr], https: bool, admitted: impl Fn(IpAddr) -> bool) -> bool {
    !ips.is_empty()
        && ips
            .iter()
            .all(|ip| admitted(*ip) && (https || shared::net::is_private_ip(*ip)))
}

/// ETag rendu par le stockage : 1 a `MAX_ETAG_LEN` octets ASCII visibles.
fn valid_etag(etag: &str) -> bool {
    (1..=MAX_ETAG_LEN).contains(&etag.len()) && etag.bytes().all(|b| b.is_ascii_graphic())
}

/// Versions TLS vers les stockages : 1.3 et 1.2 (des stockages compatibles
/// S3 ne parlent encore que TLS 1.2).
const STORAGE_TLS_VERSIONS: &[&rustls::SupportedProtocolVersion] =
    &[&rustls::version::TLS13, &rustls::version::TLS12];

/// TLS vers les stockages : fournisseur commun (`shared::tls`), racines
/// `webpki-roots`, versions `STORAGE_TLS_VERSIONS`.
fn storage_tls() -> Result<rustls::ClientConfig, rustls::Error> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Ok(
        rustls::ClientConfig::builder_with_provider(Arc::new(shared::tls::provider()))
            .with_protocol_versions(STORAGE_TLS_VERSIONS)?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// Echec de l'envoi d'une partie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutError {
    /// URL refusee (`403`, signature expiree) : en demander une autre.
    Expired,
    /// Adresse refusee par la garde : jamais reessaye.
    Refused,
    /// Reseau, delai ou reponse inattendue.
    Failed,
}

/// Client des URL presignees : `reqwest` sans redirection ni proxy, racines
/// `webpki-roots`, adresses verifiees et epinglees a chaque requete.
#[derive(Clone, Debug)]
pub struct Uploader {
    allow_private: bool,
    /// Tests seulement : admet la boucle locale (faux serveur).
    loopback: bool,
    /// Tests seulement : tout nom se resout vers la boucle locale.
    names_to_loopback: bool,
    part_timeout: Duration,
    idle_timeout: Duration,
}

impl Uploader {
    pub fn new(allow_private: bool) -> Self {
        Self {
            allow_private,
            loopback: false,
            names_to_loopback: false,
            part_timeout: PART_TIMEOUT,
            idle_timeout: READ_IDLE_TIMEOUT,
        }
    }

    /// Tests : les noms se resolvent vers la boucle locale (faux serveur sur
    /// 127.0.0.1), que la garde admet ici. Une `PresignedUrl` refuse une
    /// adresse de bouclage litterale ; la garde la refuse toujours, meme
    /// avec `allow_private`.
    #[cfg(test)]
    pub(crate) fn allowing_loopback(allow_private: bool) -> Self {
        Self {
            loopback: true,
            names_to_loopback: true,
            ..Self::new(allow_private)
        }
    }

    /// Tests : les noms se resolvent vers la boucle locale, que la garde
    /// refuse (comme en production).
    #[cfg(test)]
    pub(crate) fn resolving_to_loopback(allow_private: bool) -> Self {
        Self {
            names_to_loopback: true,
            ..Self::new(allow_private)
        }
    }

    #[cfg(test)]
    pub(crate) fn with_timeouts(mut self, part: Duration, idle: Duration) -> Self {
        self.part_timeout = part;
        self.idle_timeout = idle;
        self
    }

    fn admitted(&self, ip: IpAddr) -> bool {
        (self.loopback && ip.to_canonical().is_loopback()) || ip_allowed(ip, self.allow_private)
    }

    /// Client pour cette URL : schema admis, hote resolu et verifie,
    /// adresses epinglees. `unreachable` : message d'une resolution en echec.
    async fn client(
        &self,
        url: &PresignedUrl,
        timeout: Option<Duration>,
        unreachable: &'static str,
    ) -> Result<(reqwest::Client, reqwest::Url), &'static str> {
        // Seul acces a l'URL en clair ; la garde des adresses resolues
        // ci-dessous reste une seconde couche.
        let checked = url
            .checked(self.allow_private)
            .map_err(|_| msg::ENDPOINT_REFUSED)?;
        let parsed = reqwest::Url::parse(checked.as_str()).map_err(|_| msg::ENDPOINT_REFUSED)?;
        let https = match parsed.scheme() {
            "https" => true,
            "http" => false,
            _ => return Err(msg::ENDPOINT_REFUSED),
        };
        let port = parsed
            .port_or_known_default()
            .ok_or(msg::ENDPOINT_REFUSED)?;
        // Hote de l'URL analysee (`Url::host`, forme WHATWG normalisee : une
        // IPv4 numerique ecrite autrement y devient litterale) ; litterale,
        // elle passe la garde, sinon le nom est resolu puis epingle.
        let host = parsed.host_str().ok_or(msg::ENDPOINT_REFUSED)?;
        let literal = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host)
            .parse::<IpAddr>()
            .ok();
        let (domain, ips) = match literal {
            Some(ip) => (None, vec![ip]),
            None if self.names_to_loopback => {
                (Some(host.to_string()), vec![IpAddr::from([127, 0, 0, 1])])
            }
            None => {
                let found =
                    tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, port)))
                        .await
                        .map_err(|_| unreachable)?
                        .map_err(|_| unreachable)?;
                (Some(host.to_string()), found.map(|a| a.ip()).collect())
            }
        };
        if !addresses_admitted(&ips, https, |ip| self.admitted(ip)) {
            return Err(msg::ENDPOINT_REFUSED);
        }
        let tls = storage_tls().map_err(|_| unreachable)?;
        let mut builder = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .https_only(!self.allow_private)
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_max_idle_per_host(0)
            .user_agent(concat!("ciphera-agent/", env!("CARGO_PKG_VERSION")));
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        if let Some(domain) = &domain {
            let pinned: Vec<SocketAddr> = ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect();
            builder = builder.resolve_to_addrs(domain, &pinned);
        }
        // Erreur jamais formatee (elle contiendrait l'URL).
        let client = builder.build().map_err(|_| unreachable)?;
        Ok((client, parsed))
    }

    /// Envoie une partie : rend son ETag.
    pub async fn put_part(&self, url: &PresignedUrl, bytes: Bytes) -> Result<String, PutError> {
        let (client, target) = self
            .client(url, Some(self.part_timeout), msg::UPLOAD_FAILED)
            .await
            .map_err(|m| {
                if m == msg::ENDPOINT_REFUSED {
                    PutError::Refused
                } else {
                    PutError::Failed
                }
            })?;
        let response = match client.put(target).body(bytes).send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("envoi d'une partie : {}", error_kind(&e.without_url()));
                return Err(PutError::Failed);
            }
        };
        let status = response.status();
        if status == reqwest::StatusCode::FORBIDDEN {
            return Err(PutError::Expired);
        }
        if !status.is_success() {
            tracing::warn!("envoi d'une partie : reponse {}", status.as_u16());
            return Err(PutError::Failed);
        }
        match response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
        {
            Some(etag) if valid_etag(etag) => Ok(etag.to_string()),
            _ => {
                tracing::warn!("envoi d'une partie : ETag absent ou invalide");
                Err(PutError::Failed)
            }
        }
    }

    /// Lit un objet avec `If-Match: etag` : un objet remplace (`412`) ou
    /// d'une autre taille que `size` donne `INTEGRITY_FAILED` avant toute
    /// lecture ; `403`, `URL_EXPIRED`. Le flux echoue apres
    /// `READ_IDLE_TIMEOUT` sans octet.
    pub async fn download(
        &self,
        url: &PresignedUrl,
        etag: &str,
        size: u64,
    ) -> Result<Body, &'static str> {
        let (client, target) = self.client(url, None, msg::DOWNLOAD_FAILED).await?;
        let request = client
            .get(target)
            .header(reqwest::header::IF_MATCH, etag)
            .send();
        let response = match tokio::time::timeout(self.idle_timeout, request).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                tracing::warn!("lecture d'un objet : {}", error_kind(&e.without_url()));
                return Err(msg::DOWNLOAD_FAILED);
            }
            Err(_) => {
                tracing::warn!("lecture d'un objet : delai depasse");
                return Err(msg::DOWNLOAD_FAILED);
            }
        };
        let status = response.status();
        match status {
            reqwest::StatusCode::OK => {}
            reqwest::StatusCode::FORBIDDEN => return Err(msg::URL_EXPIRED),
            reqwest::StatusCode::PRECONDITION_FAILED => return Err(msg::INTEGRITY_FAILED),
            other => {
                tracing::warn!("lecture d'un objet : reponse {}", other.as_u16());
                return Err(msg::DOWNLOAD_FAILED);
            }
        }
        if response.content_length().is_some_and(|n| n != size) {
            return Err(msg::INTEGRITY_FAILED);
        }
        let idle = self.idle_timeout;
        let stream = futures_util::stream::unfold(Some(response), move |state| async move {
            let mut response = state?;
            match tokio::time::timeout(idle, response.chunk()).await {
                Ok(Ok(Some(chunk))) => Some((Ok(chunk), Some(response))),
                Ok(Ok(None)) => None,
                Ok(Err(e)) => {
                    tracing::warn!("lecture d'un objet : {}", error_kind(&e.without_url()));
                    Some((Err(msg::DOWNLOAD_FAILED), None))
                }
                Err(_) => {
                    tracing::warn!("lecture d'un objet : aucun octet pendant 60 s");
                    Some((Err(msg::DOWNLOAD_FAILED), None))
                }
            }
        });
        Ok(Box::pin(stream))
    }
}

/// Nature d'une erreur de `reqwest`, pour le journal (jamais son texte).
fn error_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "delai depasse"
    } else if e.is_connect() {
        "connexion impossible"
    } else {
        "erreur de transport"
    }
}

/// Lit un objet (voir [`Uploader::download`]).
pub async fn download(
    url: &PresignedUrl,
    etag: &str,
    size: u64,
    allow_private: bool,
) -> Result<Body, &'static str> {
    Uploader::new(allow_private).download(url, etag, size).await
}

/// URL de parties recues du plan de controle (`BackupPartUrls`).
pub type PartUrls = (u16, Vec<PresignedUrl>);

/// Parties envoyees sur des URL presignees demandees au plan de controle
/// (`BackupPartsWanted`) : `URLS_AHEAD` d'avance au plus, redemandees apres
/// `URL_WAIT` sans reponse, `PART_TRIES` essais par partie (une URL refusee
/// en `403` est remplacee).
pub struct PresignedSink {
    run_id: Uuid,
    allow_private: bool,
    outbox: mpsc::Sender<AgentToControl>,
    urls: mpsc::Receiver<PartUrls>,
    uploader: Uploader,
    /// URL connues, de la partie courante a `URLS_AHEAD - 1` apres elle.
    known: BTreeMap<u16, PresignedUrl>,
    /// Derniere demande : premiere et derniere partie, instant.
    asked: Option<(u16, u16, Instant)>,
}

impl PresignedSink {
    pub fn new(
        run_id: Uuid,
        allow_private: bool,
        outbox: mpsc::Sender<AgentToControl>,
        urls: mpsc::Receiver<PartUrls>,
        uploader: Uploader,
    ) -> Self {
        Self {
            run_id,
            allow_private,
            outbox,
            urls,
            uploader,
            known: BTreeMap::new(),
            asked: None,
        }
    }

    /// Garde les URL recues pour `current..current + URLS_AHEAD` ; refuse
    /// une URL `http` sans reseau prive.
    fn accept(
        &mut self,
        first: u16,
        urls: Vec<PresignedUrl>,
        current: u16,
    ) -> Result<(), &'static str> {
        let window = u32::from(current)..u32::from(current) + u32::from(URLS_AHEAD);
        for (i, url) in urls.into_iter().enumerate() {
            let part = u32::from(first) + i as u32;
            if !window.contains(&part) {
                continue;
            }
            if url.checked(self.allow_private).is_err() {
                return Err(msg::ENDPOINT_REFUSED);
            }
            self.known.insert(part as u16, url);
        }
        Ok(())
    }

    /// Demande les URL de `first..=last`, sauf si une demande qui les
    /// couvre est partie il y a moins de `URL_WAIT`.
    async fn ask(&mut self, first: u16, last: u16, force: bool) -> Result<(), &'static str> {
        let recent = self
            .asked
            .is_some_and(|(f, l, at)| f <= first && last <= l && at.elapsed() < URL_WAIT);
        if recent && !force {
            return Ok(());
        }
        let count = u8::try_from(last - first + 1).unwrap_or(1);
        self.outbox
            .send(AgentToControl::BackupPartsWanted {
                run_id: self.run_id,
                first_part: first,
                count,
            })
            .await
            .map_err(|_| msg::INTERRUPTED)?;
        self.asked = Some((first, last, Instant::now()));
        Ok(())
    }

    /// URL de `part` : connue, ou demandee (avec la suivante) et attendue.
    /// La suivante est demandee d'avance quand elle manque.
    async fn url_for(&mut self, part: u16) -> Result<PresignedUrl, &'static str> {
        while let Ok((first, urls)) = self.urls.try_recv() {
            self.accept(first, urls, part)?;
        }
        self.known.retain(|p, _| *p >= part);
        let next = (part < MAX_PARTS).then(|| part + 1);
        if let Some(url) = self.known.remove(&part) {
            if let Some(next) = next
                && !self.known.contains_key(&next)
            {
                self.ask(next, next, false).await?;
            }
            return Ok(url);
        }
        let last = match next {
            Some(n) if !self.known.contains_key(&n) => n,
            _ => part,
        };
        for attempt in 0..URL_REQUESTS {
            self.ask(part, last, attempt > 0).await?;
            let deadline = Instant::now() + URL_WAIT;
            loop {
                match tokio::time::timeout_at(deadline, self.urls.recv()).await {
                    Ok(Some((first, urls))) => {
                        self.accept(first, urls, part)?;
                        if let Some(url) = self.known.remove(&part) {
                            return Ok(url);
                        }
                    }
                    Ok(None) => return Err(msg::CANCELLED),
                    Err(_) => break,
                }
            }
        }
        Err(msg::URL_EXPIRED)
    }

    #[cfg(test)]
    fn known_len(&self) -> usize {
        self.known.len()
    }
}

impl PartSink for PresignedSink {
    async fn put(&mut self, part: u16, bytes: Bytes) -> Result<String, &'static str> {
        let mut last = msg::UPLOAD_FAILED;
        for _ in 0..PART_TRIES {
            let url = self.url_for(part).await?;
            match self.uploader.put_part(&url, bytes.clone()).await {
                Ok(etag) => return Ok(etag),
                Err(PutError::Refused) => return Err(msg::ENDPOINT_REFUSED),
                Err(PutError::Expired) => last = msg::URL_EXPIRED,
                Err(PutError::Failed) => last = msg::UPLOAD_FAILED,
            }
            // URL utilisee : la suivante tentative en demande une autre.
            self.asked = None;
        }
        Err(last)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use futures_util::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// Requete vue par le faux serveur.
    #[derive(Clone, Debug)]
    pub(crate) struct Seen {
        pub method: String,
        pub target: String,
        pub headers: Vec<(String, String)>,
        pub body_len: usize,
    }

    impl Seen {
        pub(crate) fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
    }

    /// Reponse du faux serveur : statut, en-tetes, corps.
    #[derive(Clone, Debug)]
    pub(crate) struct Reply {
        pub status: u16,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
        /// Ne repond jamais (delai depasse).
        pub silent: bool,
    }

    impl Reply {
        pub(crate) fn status(status: u16) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: Vec::new(),
                silent: false,
            }
        }

        pub(crate) fn header(mut self, name: &str, value: &str) -> Self {
            self.headers.push((name.to_string(), value.to_string()));
            self
        }

        pub(crate) fn body(mut self, body: Vec<u8>) -> Self {
            self.body = body;
            self
        }
    }

    /// Faux serveur HTTP/1.1 sur 127.0.0.1 : `reply` choisit la reponse de
    /// chaque requete (vue et rang).
    pub(crate) async fn fake_server(
        reply: impl Fn(&Seen, usize) -> Reply + Send + Sync + 'static,
    ) -> (SocketAddr, Arc<Mutex<Vec<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let reply = Arc::new(reply);
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let log = log.clone();
                let reply = reply.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let head_end = loop {
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let mut lines = head.split("\r\n");
                    let mut first = lines.next().unwrap_or("").split(' ');
                    let method = first.next().unwrap_or("").to_string();
                    let target = first.next().unwrap_or("").to_string();
                    let headers: Vec<(String, String)> = lines
                        .filter_map(|l| l.split_once(':'))
                        .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
                        .collect();
                    let len: usize = headers
                        .iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.parse().ok())
                        .unwrap_or(0);
                    let mut body_len = buf.len() - head_end;
                    while body_len < len {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => body_len += n,
                        }
                    }
                    let request = Seen {
                        method,
                        target,
                        headers,
                        body_len,
                    };
                    let rank = {
                        let mut log = log.lock().unwrap();
                        log.push(request.clone());
                        log.len() - 1
                    };
                    let r = reply(&request, rank);
                    if r.silent {
                        tokio::time::sleep(Duration::from_secs(3600)).await;
                        return;
                    }
                    let mut out = format!("HTTP/1.1 {} X\r\nconnection: close\r\n", r.status);
                    for (n, v) in &r.headers {
                        out.push_str(&format!("{n}: {v}\r\n"));
                    }
                    out.push_str(&format!("content-length: {}\r\n\r\n", r.body.len()));
                    let _ = sock.write_all(out.as_bytes()).await;
                    let _ = sock.write_all(&r.body).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (addr, seen)
    }

    /// Marqueur aleatoire (signature simulee), jamais litteral.
    pub(crate) fn marker() -> String {
        Uuid::new_v4().simple().to_string()
    }

    /// Nom du faux stockage (resolu vers la boucle locale par les clients
    /// de test).
    pub(crate) const FAKE_HOST: &str = "s3.ciphera.test";

    /// URL presignee simulee vers le port de `addr`, signature `sig`.
    pub(crate) fn url(addr: SocketAddr, path: &str, sig: &str) -> PresignedUrl {
        PresignedUrl::new(format!(
            "http://{FAKE_HOST}:{}{path}?X-Amz-Credential={sig}&X-Amz-Signature={sig}",
            addr.port()
        ))
        .unwrap()
    }

    fn sink(
        allow_private: bool,
    ) -> (
        PresignedSink,
        mpsc::Receiver<AgentToControl>,
        mpsc::Sender<PartUrls>,
    ) {
        let (outbox, out_rx) = mpsc::channel(64);
        let (urls_tx, urls_rx) = mpsc::channel(16);
        let sink = PresignedSink::new(
            Uuid::new_v4(),
            allow_private,
            outbox,
            urls_rx,
            Uploader::allowing_loopback(allow_private),
        );
        (sink, out_rx, urls_tx)
    }

    fn wanted(m: AgentToControl) -> (u16, u8) {
        match m {
            AgentToControl::BackupPartsWanted {
                first_part, count, ..
            } => (first_part, count),
            other => panic!("BackupPartsWanted attendu : {other:?}"),
        }
    }

    #[test]
    fn guard_refuses_one_bad_address_among_many() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let guard = |ip| ip_allowed(ip, true);
        // Bouclage toujours refuse, meme avec allow_private.
        assert!(!addresses_admitted(&[ip("127.0.0.1")], true, guard));
        assert!(!addresses_admitted(&[ip("::1")], false, guard));
        // Une adresse publique et une de bouclage : refuse.
        assert!(!addresses_admitted(
            &[ip("203.0.113.7"), ip("127.0.0.1")],
            true,
            |ip| ip_allowed(ip, false)
        ));
        // http nomme : seulement des adresses privees.
        assert!(!addresses_admitted(
            &[ip("10.0.0.2"), ip("203.0.113.7")],
            false,
            guard
        ));
        assert!(addresses_admitted(
            &[ip("10.0.0.2"), ip("172.17.0.3")],
            false,
            guard
        ));
        // https : privee seulement avec allow_private.
        assert!(!addresses_admitted(&[ip("10.0.0.2")], true, |ip| {
            ip_allowed(ip, false)
        }));
        assert!(addresses_admitted(&[ip("203.0.113.7")], true, |ip| {
            ip_allowed(ip, false)
        }));
        assert!(!addresses_admitted(&[], true, guard));
    }

    #[tokio::test]
    async fn loopback_is_refused_even_with_allow_private() {
        let (addr, seen) = fake_server(|_, _| Reply::status(200).header("etag", "\"e\"")).await;
        // Adresse de bouclage litterale : refusee des la forme de l'URL.
        for literal in [
            "http://127.0.0.1:9/o?s",
            "https://[::1]/o?s",
            "https://0x7f000001/o?s",
        ] {
            assert!(PresignedUrl::new(literal.to_string()).is_err(), "{literal}");
        }
        // Nom resolu vers la boucle locale : refuse par la garde de l'agent.
        let u = url(addr, "/o", &marker());
        let put = Uploader::resolving_to_loopback(true)
            .put_part(&u, Bytes::from_static(b"x"))
            .await;
        assert_eq!(put, Err(PutError::Refused));
        let got = Uploader::resolving_to_loopback(true)
            .download(&u, "\"e\"", 1)
            .await
            .err();
        assert_eq!(got, Some(msg::ENDPOINT_REFUSED));
        // http refuse sans reseau prive.
        let put = Uploader::allowing_loopback(false)
            .put_part(&u, Bytes::from_static(b"x"))
            .await;
        assert_eq!(put, Err(PutError::Refused));
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn expired_url_is_requested_again() {
        let (addr, seen) = fake_server(|_, rank| {
            if rank == 0 {
                Reply::status(403)
            } else {
                Reply::status(200).header("ETag", "\"p1\"")
            }
        })
        .await;
        let (mut sink, mut out, urls) = sink(true);
        let task = tokio::spawn(async move {
            let r = sink.put(1, Bytes::from_static(b"partie")).await;
            (r, sink)
        });
        assert_eq!(wanted(out.recv().await.unwrap()), (1, 2));
        urls.send((
            1,
            vec![url(addr, "/a", &marker()), url(addr, "/b", &marker())],
        ))
        .await
        .unwrap();
        // 403 : URL de la partie 1 redemandee seule (la 2 est connue).
        assert_eq!(wanted(out.recv().await.unwrap()), (1, 1));
        urls.send((1, vec![url(addr, "/c", &marker())]))
            .await
            .unwrap();
        let (r, _) = task.await.unwrap();
        assert_eq!(r.as_deref(), Ok("\"p1\""));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].target.starts_with("/a?") && seen[1].target.starts_with("/c?"));
        assert!(seen.iter().all(|s| s.method == "PUT" && s.body_len == 6));
    }

    #[tokio::test(start_paused = true)]
    async fn lost_url_reply_is_requested_again() {
        let (mut sink, mut out, _urls) = sink(true);
        let start = Instant::now();
        let task = tokio::spawn(async move { sink.put(1, Bytes::from_static(b"x")).await });
        assert_eq!(wanted(out.recv().await.unwrap()), (1, 2));
        // Aucune reponse : la meme demande repart apres URL_WAIT.
        assert_eq!(wanted(out.recv().await.unwrap()), (1, 2));
        assert!(start.elapsed() >= URL_WAIT);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn url_requests_give_up_as_expired() {
        let (mut sink, mut out, _urls) = sink(true);
        let task = tokio::spawn(async move { sink.put(1, Bytes::from_static(b"x")).await });
        for _ in 0..URL_REQUESTS {
            wanted(out.recv().await.unwrap());
        }
        assert_eq!(task.await.unwrap(), Err(msg::URL_EXPIRED));
    }

    #[tokio::test]
    async fn at_most_two_urls_ahead() {
        let (addr, _seen) = fake_server(|s, _| {
            let tag = format!("\"{}\"", &s.target[1..s.target.find('?').unwrap()]);
            Reply::status(200).header("ETag", &tag)
        })
        .await;
        let (mut sink, mut out, urls) = sink(true);
        // Le plan de controle repond toujours par 16 URL : l'agent n'en
        // garde que deux.
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            while let Some(m) = out.recv().await {
                let (first, count) = wanted(m);
                log.lock().unwrap().push(count);
                let urls_for: Vec<_> = (0..16)
                    .map(|i| url(addr, &format!("/{}", first + i), &marker()))
                    .collect();
                let _ = urls.send((first, urls_for)).await;
            }
        });
        for part in 1..=6u16 {
            let etag = sink.put(part, Bytes::from_static(b"x")).await.unwrap();
            assert_eq!(etag, format!("\"{part}\""));
            assert!(sink.known_len() <= usize::from(URLS_AHEAD));
        }
        let asked = asked.lock().unwrap();
        assert!(!asked.is_empty());
        assert!(asked.iter().all(|c| *c >= 1 && u16::from(*c) <= URLS_AHEAD));
    }

    #[tokio::test]
    async fn redirect_not_followed_by_uploader() {
        let (other, other_seen) =
            fake_server(|_, _| Reply::status(200).header("ETag", "\"x\"")).await;
        let location = format!("http://{other}/ailleurs");
        let (addr, seen) =
            fake_server(move |_, _| Reply::status(307).header("Location", &location)).await;
        let up = Uploader::allowing_loopback(true);
        let r = up
            .put_part(&url(addr, "/o", &marker()), Bytes::from_static(b"x"))
            .await;
        assert_eq!(r, Err(PutError::Failed));
        let r = up
            .download(&url(addr, "/o", &marker()), "\"x\"", 1)
            .await
            .err();
        assert_eq!(r, Some(msg::DOWNLOAD_FAILED));
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert!(other_seen.lock().unwrap().is_empty());
    }

    #[test]
    fn storage_tls_offers_tls_1_2_and_1_3() {
        let versions: Vec<_> = STORAGE_TLS_VERSIONS.iter().map(|v| v.version).collect();
        assert_eq!(
            versions,
            [
                rustls::ProtocolVersion::TLSv1_3,
                rustls::ProtocolVersion::TLSv1_2
            ]
        );
        // Le fournisseur commun accepte les deux.
        storage_tls().unwrap();
    }

    /// Variable qui marque le processus enfant du test du proxy.
    const PROXY_CHILD: &str = "CIPHERA_TEST_PROXY_CHILD";

    /// Lance ce test seul dans un processus enfant, les variables de proxy
    /// posees par le parent : l'environnement des autres tests n'est pas
    /// touche (pas de `set_var`). Le faux proxy tourne dans le parent et
    /// compte ses connexions.
    #[test]
    fn proxy_environment_is_ignored() {
        if std::env::var_os(PROXY_CHILD).is_some() {
            proxy_child();
            return;
        }
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        std::thread::spawn(move || {
            for sock in proxy.incoming() {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                drop(sock);
            }
        });
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "backup::transfer::tests::proxy_environment_is_ignored",
                "--test-threads=1",
            ])
            .env(PROXY_CHILD, "1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy");
        for name in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            child.env(name, &proxy_url);
        }
        let out = child.output().unwrap();
        assert!(
            out.status.success(),
            "enfant en echec : {}",
            String::from_utf8_lossy(&out.stdout)
        );
        // Le temoin de l'enfant est passe par le proxy, et lui seul.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while hits.load(std::sync::atomic::Ordering::SeqCst) == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "seul le temoin passe par le proxy"
        );
    }

    /// Corps du test du proxy, dans l'enfant.
    fn proxy_child() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (addr, seen) =
                    fake_server(|_, _| Reply::status(200).header("ETag", "\"ok\"")).await;
                let r = Uploader::allowing_loopback(true)
                    .put_part(&url(addr, "/o", &marker()), Bytes::from_static(b"x"))
                    .await;
                assert_eq!(r.as_deref(), Ok("\"ok\""));
                // Temoin : un client sans `no_proxy` passe bien par le faux
                // proxy (qui coupe la connexion).
                let control = reqwest::Client::builder()
                    .tls_backend_preconfigured(
                        rustls::ClientConfig::builder_with_provider(Arc::new(
                            shared::tls::provider(),
                        ))
                        .with_safe_default_protocol_versions()
                        .unwrap()
                        .with_root_certificates(rustls::RootCertStore::empty())
                        .with_no_client_auth(),
                    )
                    .build()
                    .unwrap()
                    .get(format!("http://{addr}/temoin"))
                    .send()
                    .await;
                assert!(control.is_err());
                assert_eq!(seen.lock().unwrap().len(), 1);
            });
    }

    #[tokio::test]
    async fn download_sends_if_match_and_checks_status_and_length() {
        let (addr, seen) = fake_server(|s, _| match s.header("if-match") {
            Some("\"bon\"") => Reply::status(200).body(b"abcdef".to_vec()),
            _ => Reply::status(412),
        })
        .await;
        let up = Uploader::allowing_loopback(true);
        let mut body = up
            .download(&url(addr, "/o", &marker()), "\"bon\"", 6)
            .await
            .unwrap();
        let mut got = Vec::new();
        while let Some(chunk) = body.next().await {
            got.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(got, b"abcdef");
        // Objet remplace (autre ETag) : 412.
        let r = up
            .download(&url(addr, "/o", &marker()), "\"autre\"", 6)
            .await
            .err();
        assert_eq!(r, Some(msg::INTEGRITY_FAILED));
        // Taille annoncee differente : refus avant lecture.
        let r = up
            .download(&url(addr, "/o", &marker()), "\"bon\"", 7)
            .await
            .err();
        assert_eq!(r, Some(msg::INTEGRITY_FAILED));
        assert!(seen.lock().unwrap().iter().all(|s| s.method == "GET"));
        let (expired, _) = fake_server(|_, _| Reply::status(403)).await;
        let r = up
            .download(&url(expired, "/o", &marker()), "\"bon\"", 6)
            .await
            .err();
        assert_eq!(r, Some(msg::URL_EXPIRED));
    }

    /// Tampon des journaux captures.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn presigned_url_never_logged() {
        let logs = Captured::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let sig = marker();
        let (forbidden, _) = fake_server(|_, _| Reply::status(403)).await;
        let (failing, _) = fake_server(|_, _| Reply::status(500)).await;
        let (silent, _) = fake_server(|_, _| Reply {
            silent: true,
            ..Reply::status(200)
        })
        .await;
        // Port ferme : connexion refusee.
        let closed = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap()
        };
        let up = Uploader::allowing_loopback(true)
            .with_timeouts(Duration::from_millis(300), Duration::from_millis(300));
        let mut errors = Vec::new();
        for addr in [forbidden, failing, silent, closed] {
            let u = url(addr, "/objet", &sig);
            errors.push(format!(
                "{:?}",
                up.put_part(&u, Bytes::from_static(b"x")).await
            ));
            errors.push(format!("{:?}", up.download(&u, "\"e\"", 1).await.err()));
            errors.push(format!("{u:?} {u}"));
        }
        let logs = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
        assert!(logs.contains("lecture d'un objet"), "journaux captures");
        for text in errors.iter().chain(std::iter::once(&logs)) {
            assert!(!text.contains(&sig), "signature presente");
            assert!(!text.contains("X-Amz-Signature"), "requete presente");
        }
    }
}
