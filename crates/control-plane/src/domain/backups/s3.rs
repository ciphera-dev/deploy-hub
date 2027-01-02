//! Client S3 du plan de controle (D1 et D2 de la tranche 4).
//!
//! Le plan de controle signe lui-meme ses requetes S3 en SigV4 (`rusty-s3`,
//! sans entree-sortie) et ne donne aux noeuds que des URL presignees
//! (`proto::PresignedUrl`), pour un objet precis et une duree courte : un
//! noeud ne voit jamais les cles S3.
//!
//! Chaque requete du plan de controle :
//! - revalide l'endpoint enregistre avec le reglage de l'instance ;
//! - ne vise que des cles sous `<prefixe du bucket>ciphera/` ;
//! - lit l'hote de l'URL signee (`Url::host`) : une IP litterale est jugee
//!   telle quelle, un nom est resolu, et **une seule** adresse refusee par
//!   `shared::backups::ip_allowed` suffit a refuser la requete ;
//! - n'admet `http` que vers des adresses privees ;
//! - epingle les adresses verifiees (`resolve_to_addrs`) : le DNS ne change
//!   pas entre le controle et la connexion ;
//! - ne suit aucune redirection, n'utilise aucun proxy (`no_proxy`), et
//!   s'arrete apres 30 s ;
//! - lit la reponse sur 64 Kio au plus (1 Mio pour un listage) et ne la
//!   journalise jamais.
//!
//! Les suppressions en masse sont typees ([`S3::delete_server`],
//! [`S3::delete_set`]) : le prefixe est construit ici, et seules les cles de
//! la forme de `shared::backups::object_key` (ou l'objet de test) sont
//! supprimees.
//!
//! Aucune erreur ne porte de texte venu du serveur ou de `reqwest` : le
//! `Display` d'une `reqwest::Error` contient l'URL, donc la signature.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use proto::{MAX_ETAG_LEN, PartEtag, PresignedUrl};
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG, HeaderMap, HeaderValue};
use reqwest::{Method, StatusCode};
use rusty_s3::actions::{
    AbortMultipartUpload, CompleteMultipartUpload, CompleteMultipartUploadResponse,
    CreateMultipartUpload, DeleteObject, DeleteObjects, DeleteObjectsResponse, GetObject,
    HeadObject, ListObjectsV2, ObjectIdentifier, PutObject, UploadPart,
};
use rusty_s3::{S3Action, UrlStyle};
use shared::backups::{self, Endpoint, EndpointError};
use shared::ids::ServerId;
use shared::net;
use url::{Host, Url};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{BackupError, Credentials};
use crate::domain::domains::dns::DnsResolver;

/// Delai d'une requete du plan de controle.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Delai d'etablissement de la connexion.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Duree de validite de la signature d'une requete du plan de controle.
/// Envoyee aussitot ; 15 min laissent de la marge a une horloge du plan de
/// controle en retard sur celle du fournisseur.
const CONTROL_URL_TTL: Duration = Duration::from_secs(900);
/// Corps de reponse lu au plus (D14).
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// Corps d'une reponse `ListObjectsV2` ou `DeleteObjects` lu au plus (D14).
pub const MAX_LIST_BYTES: usize = 1024 * 1024;
/// Cles demandees au plus par listage (plafond de S3).
const LIST_MAX_KEYS: u32 = 1000;
/// Identifiant d'envoi multipart admis au plus. Meme entierement encode
/// (`%XX`), il laisse l'URL d'une partie sous `proto::MAX_PRESIGNED_URL_LEN`
/// (test `presigned_urls_pass_the_proto_check`).
pub const MAX_UPLOAD_ID_LEN: usize = 512;
/// Cle d'objet admise au plus (limite de S3).
const MAX_KEY_LEN: usize = 1024;
/// Suffixe des objets (`shared::backups::object_key`).
const OBJECT_SUFFIX: &str = ".cphb.zst.age";
/// Prefixe de l'objet de test d'une destination ([`S3::test`]).
const PROBE_PREFIX: &str = ".test-";

/// Codes d'erreur S3 qui disent que les cles sont refusees.
const DENIED_CODES: [&str; 7] = [
    "AccessDenied",
    "InvalidAccessKeyId",
    "SignatureDoesNotMatch",
    "AllAccessDisabled",
    "AccountProblem",
    "InvalidToken",
    "InvalidSecurity",
];

/// Codes d'erreur S3 d'une requete expiree ou d'une horloge decalee.
const EXPIRED_CODES: [&str; 3] = ["RequestTimeTooSkewed", "RequestExpired", "ExpiredToken"];

/// Bucket d'une destination, avec ses cles en clair. `Debug` masque.
pub struct Bucket {
    pub endpoint: Endpoint,
    pub region: String,
    pub name: String,
    /// Prefixe des cles, deja valide (`shared::backups::valid_prefix`).
    pub prefix: String,
    pub path_style: bool,
    pub credentials: Credentials,
}

impl fmt::Debug for Bucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bucket")
            .field("endpoint", &self.endpoint.to_url())
            .field("region", &self.region)
            .field("name", &self.name)
            .field("prefix", &self.prefix)
            .field("path_style", &self.path_style)
            .field("credentials", &"<masque>")
            .finish()
    }
}

impl Bucket {
    /// Racine des cles de Ciphera : `<prefixe>ciphera/`.
    fn root(&self) -> String {
        format!("{}ciphera/", self.prefix)
    }
}

/// Echec d'une requete S3. Messages fixes : jamais la reponse du serveur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum S3Error {
    /// Connexion impossible, delai depasse, resolution en echec, ou erreur
    /// passagere du serveur (5xx, 408, 429).
    Unreachable,
    /// Cles refusees (401, 403, ou code d'erreur d'authentification).
    Denied,
    /// Requete expiree ou horloge du plan de controle trop decalee
    /// (`RequestTimeTooSkewed`, « Request has expired ») : ce ne sont pas
    /// les cles.
    Expired,
    /// Bucket introuvable (`NoSuchBucket`).
    NoSuchBucket,
    /// Endpoint ou adresse refuses par la garde (D2).
    Refused(EndpointError),
    /// Reponse inattendue, redirection, corps trop long ou illisible, cle
    /// hors de la forme attendue, ou parametre invalide.
    Invalid,
}

impl fmt::Display for S3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            S3Error::Unreachable => "destination injoignable",
            S3Error::Denied => "acces refuse par la destination",
            S3Error::Expired => "requete expiree : horloge du plan de controle a verifier",
            S3Error::NoSuchBucket => "bucket introuvable",
            S3Error::Refused(_) => "adresse de la destination refusee",
            S3Error::Invalid => "reponse inattendue de la destination",
        })
    }
}

impl std::error::Error for S3Error {}

impl From<S3Error> for BackupError {
    fn from(e: S3Error) -> Self {
        match e {
            S3Error::Unreachable | S3Error::Invalid | S3Error::Expired => {
                BackupError::DestinationUnreachable
            }
            S3Error::Denied => BackupError::DestinationDenied,
            S3Error::NoSuchBucket => BackupError::NoSuchBucket,
            S3Error::Refused(e) => BackupError::InvalidDestination(e),
        }
    }
}

/// Bilan d'une suppression en masse : le nombre d'objets supprimes reste
/// connu meme si elle s'arrete sur une erreur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Purge {
    pub deleted: u32,
    pub error: Option<S3Error>,
}

/// Client S3 du plan de controle.
#[derive(Clone)]
pub struct S3 {
    /// `CIPHERA_BACKUP_ALLOW_PRIVATE_ENDPOINTS=1` : adresses privees et
    /// `http` admis (MinIO du reseau local).
    allow_private: bool,
    dns: Arc<dyn DnsResolver>,
    /// TLS du fournisseur commun, racines webpki-roots ; `None` si la
    /// configuration est impossible (toute requete est alors refusee).
    tls: Option<rustls::ClientConfig>,
    timeout: Duration,
    /// Tests seulement : admet le bouclage (faux S3 sur 127.0.0.1).
    #[cfg(test)]
    allow_loopback: bool,
}

impl fmt::Debug for S3 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3")
            .field("allow_private", &self.allow_private)
            .finish_non_exhaustive()
    }
}

impl S3 {
    pub fn new(allow_private: bool, dns: Arc<dyn DnsResolver>) -> Self {
        S3 {
            allow_private,
            dns,
            tls: tls_config(),
            timeout: REQUEST_TIMEOUT,
            #[cfg(test)]
            allow_loopback: false,
        }
    }

    /// Tests : admet le bouclage (faux S3 sur 127.0.0.1) et les adresses
    /// privees, comme `Mailer::allowing_private`.
    #[cfg(test)]
    fn allowing_loopback(mut self) -> Self {
        self.allow_loopback = true;
        self.allow_private = true;
        self
    }

    /// Tests : delai d'une requete.
    #[cfg(test)]
    fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Verifie une destination : `PUT`, `HEAD` puis `DELETE` de
    /// `<prefix>ciphera/.test-<16 hex>`. L'objet est supprime meme si le
    /// `HEAD` echoue.
    pub async fn test(&self, b: &Bucket) -> Result<(), S3Error> {
        let bucket = self.bucket(b)?;
        let creds = credentials(b);
        let probe = format!("{}{PROBE_PREFIX}{}", b.root(), probe_suffix()?);
        let url = PutObject::new(&bucket, Some(&creds), &probe).sign(CONTROL_URL_TTL);
        let put = self
            .send(
                &bucket,
                Method::PUT,
                url,
                HeaderMap::new(),
                Some(b"ciphera".to_vec()),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        if !put.status.is_success() {
            return Err(refusal(put.status, &put.body));
        }
        let head = self.head_in(&bucket, &creds, &probe).await;
        let deleted = self.delete_in(&bucket, &creds, &probe).await;
        head?.ok_or(S3Error::Invalid)?;
        deleted
    }

    /// Ouvre un envoi multipart ; rend son identifiant (secret : il permet
    /// d'ajouter des parties avec une URL presignee).
    pub async fn create_multipart(
        &self,
        b: &Bucket,
        key: &str,
    ) -> Result<Zeroizing<String>, S3Error> {
        let bucket = self.bucket(b)?;
        check_key(b, key)?;
        let creds = credentials(b);
        let url = CreateMultipartUpload::new(&bucket, Some(&creds), key).sign(CONTROL_URL_TTL);
        let answer = self
            .send(
                &bucket,
                Method::POST,
                url,
                HeaderMap::new(),
                None,
                MAX_RESPONSE_BYTES,
            )
            .await?;
        if !answer.status.is_success() {
            return Err(refusal(answer.status, &answer.body));
        }
        let text = std::str::from_utf8(&answer.body).map_err(|_| S3Error::Invalid)?;
        let created = CreateMultipartUpload::parse_response(text)
            .map_err(|_| refusal(answer.status, &answer.body))?;
        let id = created.upload_id();
        if !valid_upload_id(id) {
            return Err(S3Error::Invalid);
        }
        Ok(Zeroizing::new(id.to_owned()))
    }

    /// URL d'envoi d'une partie (1 a `MAX_PARTS`), valable
    /// `PART_URL_TTL_SECS`.
    pub fn presign_part(
        &self,
        b: &Bucket,
        key: &str,
        upload_id: &str,
        part: u16,
    ) -> Result<PresignedUrl, S3Error> {
        let bucket = self.bucket(b)?;
        check_key(b, key)?;
        if !(1..=backups::MAX_PARTS).contains(&part) || !valid_upload_id(upload_id) {
            return Err(S3Error::Invalid);
        }
        let creds = credentials(b);
        let url = UploadPart::new(&bucket, Some(&creds), key, part, upload_id)
            .sign(Duration::from_secs(backups::PART_URL_TTL_SECS.into()));
        presigned(url)
    }

    /// Clot un envoi multipart. Les parties sont numerotees de 1 a n sans
    /// trou (deja verifie sur le fil par `proto`, revu ici).
    pub async fn complete_multipart(
        &self,
        b: &Bucket,
        key: &str,
        upload_id: &str,
        parts: &[PartEtag],
    ) -> Result<(), S3Error> {
        let bucket = self.bucket(b)?;
        check_key(b, key)?;
        let numbered = parts
            .iter()
            .enumerate()
            .all(|(i, p)| usize::from(p.part) == i + 1 && valid_etag(&p.etag));
        if parts.is_empty()
            || parts.len() > usize::from(backups::MAX_PARTS)
            || !numbered
            || !valid_upload_id(upload_id)
        {
            return Err(S3Error::Invalid);
        }
        let creds = credentials(b);
        let action = CompleteMultipartUpload::new(
            &bucket,
            Some(&creds),
            key,
            upload_id,
            parts.iter().map(|p| p.etag.as_str()),
        );
        // `body` consomme l'action : signer d'abord.
        let url = action.sign(CONTROL_URL_TTL);
        let body = action.body().map_err(|_| S3Error::Invalid)?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/xml"));
        let answer = self
            .send(
                &bucket,
                Method::POST,
                url,
                headers,
                Some(body.into_bytes()),
                MAX_RESPONSE_BYTES,
            )
            .await?;
        // AWS peut repondre 200 avec une erreur dans le corps.
        if !answer.status.is_success() || error_code(&answer.body).is_some() {
            return Err(refusal(answer.status, &answer.body));
        }
        let text = std::str::from_utf8(&answer.body).map_err(|_| S3Error::Invalid)?;
        CompleteMultipartUploadResponse::parse(text).map_err(|_| S3Error::Invalid)?;
        Ok(())
    }

    /// Abandonne un envoi multipart ; un envoi deja clos ou abandonne (404)
    /// n'est pas une erreur.
    pub async fn abort_multipart(
        &self,
        b: &Bucket,
        key: &str,
        upload_id: &str,
    ) -> Result<(), S3Error> {
        let bucket = self.bucket(b)?;
        check_key(b, key)?;
        if !valid_upload_id(upload_id) {
            return Err(S3Error::Invalid);
        }
        let creds = credentials(b);
        let url =
            AbortMultipartUpload::new(&bucket, Some(&creds), key, upload_id).sign(CONTROL_URL_TTL);
        let answer = self
            .send(
                &bucket,
                Method::DELETE,
                url,
                HeaderMap::new(),
                None,
                MAX_RESPONSE_BYTES,
            )
            .await?;
        gone_or_ok(&answer)
    }

    /// Taille et ETag d'un objet ; `None` s'il n'existe pas (404). Une reponse
    /// a `HEAD` n'a pas de corps : un bucket absent donne aussi `None`.
    pub async fn head(&self, b: &Bucket, key: &str) -> Result<Option<(u64, String)>, S3Error> {
        let bucket = self.bucket(b)?;
        check_key(b, key)?;
        self.head_in(&bucket, &credentials(b), key).await
    }

    /// URL de lecture, valable `GET_URL_TTL_SECS`. L'agent y ajoute
    /// `If-Match: <etag>` (en-tete non signe).
    pub fn presign_get(&self, b: &Bucket, key: &str) -> Result<PresignedUrl, S3Error> {
        let bucket = self.bucket(b)?;
        check_key(b, key)?;
        let creds = credentials(b);
        presigned(
            GetObject::new(&bucket, Some(&creds), key)
                .sign(Duration::from_secs(backups::GET_URL_TTL_SECS.into())),
        )
    }

    /// Supprime un objet ; un objet absent (404) n'est pas une erreur.
    pub async fn delete(&self, b: &Bucket, key: &str) -> Result<(), S3Error> {
        let bucket = self.bucket(b)?;
        check_key(b, key)?;
        self.delete_in(&bucket, &credentials(b), key).await
    }

    /// Supprime au plus `max` objets d'un serveur : cles
    /// `<prefixe>ciphera/<serveur>/<jeu>/<element>.cphb.zst.age`.
    pub async fn delete_server(&self, b: &Bucket, server: ServerId, max: u32) -> Purge {
        let listing = format!("{}{}/", b.root(), server.0.simple());
        self.purge(b, &listing, max).await
    }

    /// Supprime au plus `max` objets d'un jeu d'un serveur.
    pub async fn delete_set(&self, b: &Bucket, server: ServerId, set: Uuid, max: u32) -> Purge {
        let listing = format!("{}{}/{}/", b.root(), server.0.simple(), set.simple());
        self.purge(b, &listing, max).await
    }

    async fn purge(&self, b: &Bucket, listing: &str, max: u32) -> Purge {
        let mut deleted = 0;
        let error = self.purge_in(b, listing, max, &mut deleted).await.err();
        Purge { deleted, error }
    }

    /// `ListObjectsV2` sous `listing`, puis `DeleteObjects` des cles listees.
    /// Une seule cle hors de `listing` ou hors de la forme attendue arrete
    /// tout, avant la suppression du lot.
    async fn purge_in(
        &self,
        b: &Bucket,
        listing: &str,
        max: u32,
        deleted: &mut u32,
    ) -> Result<(), S3Error> {
        let bucket = self.bucket(b)?;
        let creds = credentials(b);
        let mut token: Option<String> = None;
        while *deleted < max {
            let want = (max - *deleted).min(LIST_MAX_KEYS);
            let mut list = ListObjectsV2::new(&bucket, Some(&creds));
            list.with_prefix(listing);
            list.with_max_keys(want as usize);
            if let Some(token) = &token {
                list.with_continuation_token(token.as_str());
            }
            let url = list.sign(CONTROL_URL_TTL);
            let answer = self
                .send(
                    &bucket,
                    Method::GET,
                    url,
                    HeaderMap::new(),
                    None,
                    MAX_LIST_BYTES,
                )
                .await?;
            if !answer.status.is_success() {
                return Err(refusal(answer.status, &answer.body));
            }
            let text = std::str::from_utf8(&answer.body).map_err(|_| S3Error::Invalid)?;
            let listed = ListObjectsV2::parse_response(text)
                .map_err(|_| refusal(answer.status, &answer.body))?;
            let objects: Vec<ObjectIdentifier> = listed
                .contents
                .into_iter()
                .take(want as usize)
                .map(|c| ObjectIdentifier::new(c.key))
                .collect();
            if objects.iter().any(|o| !deletable(b, listing, &o.key)) {
                return Err(S3Error::Invalid);
            }
            if objects.is_empty() {
                break;
            }
            let mut action = DeleteObjects::new(&bucket, Some(&creds), objects.iter());
            action.set_quiet(true);
            let url = action.sign(CONTROL_URL_TTL);
            let (body, md5) = action.body_with_md5().map_err(|_| S3Error::Invalid)?;
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/xml"));
            headers.insert(
                "content-md5",
                HeaderValue::from_str(&md5).map_err(|_| S3Error::Invalid)?,
            );
            let answer = self
                .send(
                    &bucket,
                    Method::POST,
                    url,
                    headers,
                    Some(body.into_bytes()),
                    MAX_LIST_BYTES,
                )
                .await?;
            if !answer.status.is_success() {
                return Err(refusal(answer.status, &answer.body));
            }
            let text = std::str::from_utf8(&answer.body).map_err(|_| S3Error::Invalid)?;
            let result = DeleteObjectsResponse::parse(text)
                .map_err(|_| refusal(answer.status, &answer.body))?;
            // Mode silencieux : seules les cles en echec sont rendues.
            let sent = u32::try_from(objects.len()).map_err(|_| S3Error::Invalid)?;
            let failed = u32::try_from(result.errors.len()).unwrap_or(u32::MAX);
            *deleted += sent.saturating_sub(failed);
            if let Some(first) = result.errors.first() {
                return Err(code_error(&first.code).unwrap_or(S3Error::Invalid));
            }
            match listed.next_continuation_token {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        Ok(())
    }

    async fn head_in(
        &self,
        bucket: &rusty_s3::Bucket,
        creds: &rusty_s3::Credentials,
        key: &str,
    ) -> Result<Option<(u64, String)>, S3Error> {
        let url = HeadObject::new(bucket, Some(creds), key).sign(CONTROL_URL_TTL);
        let answer = self
            .send(
                bucket,
                Method::HEAD,
                url,
                HeaderMap::new(),
                None,
                MAX_RESPONSE_BYTES,
            )
            .await?;
        if answer.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !answer.status.is_success() {
            return Err(refusal(answer.status, &answer.body));
        }
        let size = answer
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or(S3Error::Invalid)?;
        let etag = answer
            .headers
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .filter(|e| valid_etag(e))
            .ok_or(S3Error::Invalid)?;
        Ok(Some((size, etag.to_owned())))
    }

    async fn delete_in(
        &self,
        bucket: &rusty_s3::Bucket,
        creds: &rusty_s3::Credentials,
        key: &str,
    ) -> Result<(), S3Error> {
        let url = DeleteObject::new(bucket, Some(creds), key).sign(CONTROL_URL_TTL);
        let answer = self
            .send(
                bucket,
                Method::DELETE,
                url,
                HeaderMap::new(),
                None,
                MAX_RESPONSE_BYTES,
            )
            .await?;
        gone_or_ok(&answer)
    }

    /// Bucket `rusty-s3` d'une destination. L'endpoint enregistre est
    /// revalide avec le reglage de l'instance (il a pu changer depuis).
    fn bucket(&self, b: &Bucket) -> Result<rusty_s3::Bucket, S3Error> {
        let endpoint = backups::parse_endpoint(&b.endpoint.to_url(), self.allow_private)
            .map_err(S3Error::Refused)?;
        if !backups::valid_bucket(&b.name)
            || !backups::valid_region(&b.region)
            || !backups::valid_prefix(&b.prefix)
        {
            return Err(S3Error::Invalid);
        }
        // Une IP litterale n'a pas de sous-domaine : style de chemin.
        let literal = endpoint.host.parse::<IpAddr>().is_ok();
        let style = if b.path_style || literal {
            UrlStyle::Path
        } else {
            UrlStyle::VirtualHost
        };
        let base = Url::parse(&endpoint.to_url()).map_err(|_| S3Error::Invalid)?;
        rusty_s3::Bucket::new(base, style, b.name.clone(), b.region.clone())
            .map_err(|_| S3Error::Invalid)
    }

    /// Envoie une requete signee et lit sa reponse sur `cap` octets au plus
    /// (64 Kio pour le corps d'une erreur, lu pour son code seulement).
    async fn send(
        &self,
        bucket: &rusty_s3::Bucket,
        method: Method,
        url: Url,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
        cap: usize,
    ) -> Result<Answer, S3Error> {
        // L'URL signee vise l'hote du bucket, rien d'autre.
        let base = bucket.base_url();
        if url.scheme() != base.scheme()
            || url.host_str() != base.host_str()
            || url.port_or_known_default() != base.port_or_known_default()
        {
            return Err(S3Error::Invalid);
        }
        let client = self.client_for(&url).await?;
        let mut request = client.request(method, url).headers(headers);
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request.send().await.map_err(transport)?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = if status.is_success() {
            read_capped(response, cap).await?
        } else {
            read_capped(response, MAX_RESPONSE_BYTES)
                .await
                .unwrap_or_default()
        };
        Ok(Answer {
            status,
            headers,
            body,
        })
    }

    /// Client `reqwest` pour cette URL : hote lu par `Url::host`, IP
    /// litterale jugee telle quelle, nom resolu (une seule adresse refusee
    /// suffit), adresses epinglees, ni redirection ni proxy.
    async fn client_for(&self, url: &Url) -> Result<reqwest::Client, S3Error> {
        let https = match url.scheme() {
            "https" => true,
            "http" => false,
            _ => return Err(S3Error::Invalid),
        };
        if !https && !self.allow_private {
            return Err(S3Error::Refused(EndpointError::Scheme));
        }
        let port = url.port_or_known_default().ok_or(S3Error::Invalid)?;
        let (name, addresses) = match url.host().ok_or(S3Error::Invalid)? {
            Host::Ipv4(ip) => (None, vec![IpAddr::V4(ip)]),
            Host::Ipv6(ip) => (None, vec![IpAddr::V6(ip)]),
            Host::Domain(name) => {
                let found = self
                    .dns
                    .resolve(name)
                    .await
                    .map_err(|_| S3Error::Unreachable)?;
                (Some(name.to_owned()), found)
            }
        };
        if addresses.is_empty() {
            return Err(S3Error::Unreachable);
        }
        for ip in &addresses {
            self.check_address(*ip, https)?;
        }
        let tls = self.tls.clone().ok_or(S3Error::Invalid)?;
        let mut builder = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .https_only(https)
            .connect_timeout(CONNECT_TIMEOUT.min(self.timeout))
            .timeout(self.timeout)
            .user_agent("ciphera");
        if let Some(name) = &name {
            let pinned: Vec<SocketAddr> = addresses
                .iter()
                .map(|ip| SocketAddr::new(*ip, port))
                .collect();
            builder = builder.resolve_to_addrs(name, &pinned);
        }
        builder.build().map_err(|_| S3Error::Invalid)
    }

    /// Garde d'une adresse (D2) : `ip_allowed`, et `http` seulement vers une
    /// adresse privee.
    fn check_address(&self, ip: IpAddr, https: bool) -> Result<(), S3Error> {
        #[cfg(test)]
        let loopback = self.allow_loopback && ip.to_canonical().is_loopback();
        #[cfg(not(test))]
        let loopback = false;
        if !loopback && !backups::ip_allowed(ip, self.allow_private) {
            return Err(S3Error::Refused(EndpointError::Private));
        }
        if !https && !net::is_private_ip(ip) {
            return Err(S3Error::Refused(EndpointError::Scheme));
        }
        Ok(())
    }
}

/// Reponse lue d'une requete du plan de controle.
struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Zeroizing<Vec<u8>>,
}

/// Cles `rusty-s3` (la cle secrete y est gardee en `Zeroizing`).
fn credentials(b: &Bucket) -> rusty_s3::Credentials {
    rusty_s3::Credentials::new(
        b.credentials.access_key.as_str(),
        b.credentials.secret_key.as_str(),
    )
}

/// URL signee rendue a un noeud, passee par le controle de `proto` (longueur,
/// caracteres, base).
fn presigned(url: Url) -> Result<PresignedUrl, S3Error> {
    PresignedUrl::new(String::from(url)).map_err(|_| S3Error::Invalid)
}

/// Erreur de transport : jamais formatee (son `Display` porte l'URL signee).
fn transport(e: reqwest::Error) -> S3Error {
    let e = e.without_url();
    if e.is_builder() {
        S3Error::Invalid
    } else {
        S3Error::Unreachable
    }
}

/// Corps lu sur `cap` octets au plus ; au-dela, `Invalid`.
async fn read_capped(
    mut response: reqwest::Response,
    cap: usize,
) -> Result<Zeroizing<Vec<u8>>, S3Error> {
    if response.content_length().is_some_and(|n| n > cap as u64) {
        return Err(S3Error::Invalid);
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if body.len() + chunk.len() > cap {
            return Err(S3Error::Invalid);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// 2xx, ou 404 sur un objet ou un envoi deja absent.
fn gone_or_ok(answer: &Answer) -> Result<(), S3Error> {
    let gone =
        answer.status == StatusCode::NOT_FOUND && error_code(&answer.body) != Some("NoSuchBucket");
    if answer.status.is_success() || gone {
        Ok(())
    } else {
        Err(refusal(answer.status, &answer.body))
    }
}

/// Cause d'un refus, d'apres le code d'erreur S3 puis le statut. Le corps
/// n'est lu que pour son code (et, pour `AccessDenied`, pour savoir si la
/// requete a expire), jamais rendu.
fn refusal(status: StatusCode, body: &[u8]) -> S3Error {
    if let Some(code) = error_code(body) {
        if code == "AccessDenied" && mentions_expiry(body) {
            return S3Error::Expired;
        }
        if let Some(e) = code_error(code) {
            return e;
        }
    }
    match status.as_u16() {
        401 | 403 => S3Error::Denied,
        408 | 429 | 500..=599 => S3Error::Unreachable,
        _ => S3Error::Invalid,
    }
}

/// Erreur d'un code S3 connu.
fn code_error(code: &str) -> Option<S3Error> {
    if code == "NoSuchBucket" {
        Some(S3Error::NoSuchBucket)
    } else if EXPIRED_CODES.contains(&code) {
        Some(S3Error::Expired)
    } else if DENIED_CODES.contains(&code) {
        Some(S3Error::Denied)
    } else if matches!(
        code,
        "InternalError" | "ServiceUnavailable" | "SlowDown" | "RequestTimeout"
    ) {
        Some(S3Error::Unreachable)
    } else {
        None
    }
}

/// `<Code>…</Code>` d'un corps d'erreur S3, s'il a une forme de code.
fn error_code(body: &[u8]) -> Option<&str> {
    let code = element(body, "Code")?;
    (!code.is_empty() && code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(code)
}

/// `<Message>` d'une erreur `AccessDenied` qui parle d'expiration (« Request
/// has expired », MinIO, SeaweedFS, R2). Lu, jamais rendu.
fn mentions_expiry(body: &[u8]) -> bool {
    element(body, "Message").is_some_and(|m| m.to_ascii_lowercase().contains("expired"))
}

/// Texte du premier element `<name>` d'un corps XML.
fn element<'a>(body: &'a [u8], name: &str) -> Option<&'a str> {
    let text = std::str::from_utf8(body).ok()?;
    let open = format!("<{name}>");
    let start = text.find(&open)? + open.len();
    let len = text[start..].find(&format!("</{name}>"))?;
    Some(&text[start..start + len])
}

fn valid_etag(etag: &str) -> bool {
    (1..=MAX_ETAG_LEN).contains(&etag.len()) && etag.bytes().all(|b| b.is_ascii_graphic())
}

fn valid_upload_id(id: &str) -> bool {
    (1..=MAX_UPLOAD_ID_LEN).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic())
}

/// Cle d'objet du plan de controle : 1 a 1024 octets, sans caractere de
/// controle, sous `<prefixe>ciphera/`, et sans segment vide, `.` ou `..`.
fn check_key(b: &Bucket, key: &str) -> Result<(), S3Error> {
    let root = b.root();
    let rest = key.strip_prefix(root.as_str()).ok_or(S3Error::Invalid)?;
    let segments_ok = !rest.is_empty()
        && rest
            .split('/')
            .all(|s| !s.is_empty() && s != "." && s != "..");
    if (1..=MAX_KEY_LEN).contains(&key.len()) && !key.chars().any(char::is_control) && segments_ok {
        Ok(())
    } else {
        Err(S3Error::Invalid)
    }
}

/// Une cle listee peut-elle etre supprimee ? Elle doit etre sous `listing`
/// et avoir la forme d'un objet (`object_key`) ou de l'objet de test.
fn deletable(b: &Bucket, listing: &str, key: &str) -> bool {
    if !key.starts_with(listing) || check_key(b, key).is_err() {
        return false;
    }
    let Some(rest) = key.strip_prefix(b.root().as_str()) else {
        return false;
    };
    if let Some(probe) = rest.strip_prefix(PROBE_PREFIX) {
        return is_hex(probe, 16);
    }
    let mut parts = rest.split('/');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(server), Some(set), Some(item), None) => {
            is_hex(server, 32)
                && is_hex(set, 32)
                && item
                    .strip_suffix(OBJECT_SUFFIX)
                    .is_some_and(|id| is_hex(id, 32))
        }
        _ => false,
    }
}

/// `n` hexadecimaux minuscules exactement.
fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 16 hexadecimaux tires au hasard (nom de l'objet de test).
fn probe_suffix() -> Result<String, S3Error> {
    let mut bytes = [0u8; 8];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| S3Error::Invalid)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// TLS des destinations : fournisseur commun (`shared::tls::provider`),
/// racines webpki-roots.
fn tls_config() -> Option<rustls::ClientConfig> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Some(
        rustls::ClientConfig::builder_with_provider(Arc::new(shared::tls::provider()))
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};
    use std::future::Future;
    use std::io;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::Request;
    use axum::http::{HeaderName, Uri};
    use axum::response::{IntoResponse, Response};
    use tracing_subscriber::fmt::MakeWriter;

    use jiff::Timestamp;

    use super::*;

    // --- outillage ----------------------------------------------------------

    /// Resolveur de test : adresses fixes.
    struct Fixed(Vec<IpAddr>);

    impl DnsResolver for Fixed {
        fn resolve<'a>(
            &'a self,
            _host: &'a str,
        ) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send + 'a>> {
            let out = self.0.clone();
            Box::pin(async move { Ok(out) })
        }
    }

    fn ips(list: &[&str]) -> Arc<Fixed> {
        Arc::new(Fixed(list.iter().map(|ip| ip.parse().unwrap()).collect()))
    }

    fn random_hex(n: usize) -> String {
        let mut bytes = vec![0u8; n];
        aws_lc_rs::rand::fill(&mut bytes).unwrap();
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Cles tirees au hasard (aucun secret litteral).
    fn random_credentials() -> Credentials {
        Credentials {
            access_key: Zeroizing::new(random_hex(10).to_uppercase()),
            secret_key: Zeroizing::new(random_hex(20)),
        }
    }

    fn bucket(endpoint: &str, path_style: bool) -> Bucket {
        Bucket {
            endpoint: backups::parse_endpoint(endpoint, true).unwrap(),
            region: "us-east-1".into(),
            name: "ciphera-it".into(),
            prefix: "org-a/".into(),
            path_style,
            credentials: random_credentials(),
        }
    }

    /// Requete recue par le faux S3.
    #[derive(Clone, Debug)]
    struct Seen {
        method: Method,
        path: String,
        query: BTreeMap<String, String>,
        headers: HeaderMap,
        body: Vec<u8>,
    }

    /// Reponse programmee du faux S3.
    #[derive(Clone)]
    struct Reply {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
    }

    fn reply(status: u16) -> Reply {
        Reply {
            status,
            headers: vec![],
            body: vec![],
        }
    }

    impl Reply {
        fn header(mut self, name: &'static str, value: impl Into<String>) -> Reply {
            self.headers.push((name, value.into()));
            self
        }
        fn body(mut self, body: impl Into<Vec<u8>>) -> Reply {
            self.body = body.into();
            self
        }
    }

    /// Faux S3 sur 127.0.0.1 : note chaque requete et rend les reponses
    /// programmees dans l'ordre (200 vide ensuite).
    #[derive(Clone, Default)]
    struct Fake {
        seen: Arc<Mutex<Vec<Seen>>>,
        replies: Arc<Mutex<VecDeque<Reply>>>,
    }

    impl Fake {
        async fn start(replies: Vec<Reply>) -> (Fake, u16) {
            let fake = Fake {
                seen: Arc::default(),
                replies: Arc::new(Mutex::new(replies.into())),
            };
            let state = fake.clone();
            let app = Router::new().fallback(move |req: Request| {
                let state = state.clone();
                async move { state.handle(req).await }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            (fake, port)
        }

        async fn handle(&self, req: Request) -> Response {
            let (parts, body) = req.into_parts();
            let body: Bytes = axum::body::to_bytes(body, 8 * 1024 * 1024)
                .await
                .unwrap_or_default();
            self.seen.lock().unwrap().push(Seen {
                method: parts.method.clone(),
                path: parts.uri.path().to_owned(),
                query: query_of(&parts.uri),
                headers: parts.headers.clone(),
                body: body.to_vec(),
            });
            let next = self.replies.lock().unwrap().pop_front();
            let r = next.unwrap_or_else(|| reply(200));
            let mut res = (StatusCode::from_u16(r.status).unwrap(), r.body).into_response();
            for (name, value) in r.headers {
                res.headers_mut().insert(
                    HeaderName::from_static(name),
                    HeaderValue::from_str(&value).unwrap(),
                );
            }
            res
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    fn query_of(uri: &Uri) -> BTreeMap<String, String> {
        let url = Url::parse(&format!("http://x{uri}")).unwrap();
        url.query_pairs().into_owned().collect()
    }

    fn query_of_url(url: &str) -> BTreeMap<String, String> {
        Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    /// Client de test sur le faux S3 : le nom `s3.test` resolu sur la
    /// boucle locale.
    fn loopback() -> S3 {
        S3::new(true, ips(&["127.0.0.1"])).allowing_loopback()
    }

    fn fake_bucket(port: u16) -> Bucket {
        bucket(&format!("http://s3.test:{port}"), true)
    }

    /// Journaux captures pendant un test (tous niveaux, y compris ceux de
    /// reqwest et de hyper).
    #[derive(Clone, Default)]
    struct Logs(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Logs {
        type Writer = Logs;
        fn make_writer(&'a self) -> Logs {
            self.clone()
        }
    }

    impl Logs {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    fn capture() -> (Logs, tracing::subscriber::DefaultGuard) {
        let logs = Logs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(logs.clone())
            .finish();
        (logs, tracing::subscriber::set_default(subscriber))
    }

    const NS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

    fn error_xml(code: &str, message: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{code}</Code>\
             <Message>{message}</Message></Error>"
        )
    }

    /// URL en clair d'une URL presignee (via le controle de `proto`).
    fn text(url: &PresignedUrl) -> String {
        url.checked(true).unwrap().as_str().to_owned()
    }

    const KEY: &str = "org-a/ciphera/k";

    // --- signature ----------------------------------------------------------

    /// Exemple d'URL presignee de la documentation S3 (« Authenticating
    /// Requests: Using Query Parameters »). Les cles d'exemple d'AWS sont
    /// assemblees a l'execution. La cle `test.txt` est hors de
    /// `<prefixe>ciphera/` : la signature est faite sur le bucket de
    /// `S3::bucket`, sans l'API publique.
    #[test]
    fn sigv4_matches_aws_test_vector() {
        let b = Bucket {
            endpoint: backups::parse_endpoint("https://s3.amazonaws.com", false).unwrap(),
            region: "us-east-1".into(),
            name: "examplebucket".into(),
            prefix: String::new(),
            path_style: false,
            credentials: Credentials {
                access_key: Zeroizing::new(["AKIA", "IOSFODNN7", "EXAMPLE"].concat()),
                secret_key: Zeroizing::new(
                    ["wJalrXUtnFEMI", "/K7MDENG/", "bPxRfiCY", "EXAMPLEKEY"].concat(),
                ),
            },
        };
        let s3 = S3::new(false, ips(&["93.184.216.34"]));
        let at: Timestamp = "2013-05-24T00:00:00Z".parse().unwrap();
        let signed = GetObject::new(&s3.bucket(&b).unwrap(), Some(&credentials(&b)), "test.txt")
            .sign_with_time(Duration::from_secs(86400), &at);
        let url = text(&presigned(signed).unwrap());
        let parsed = Url::parse(&url).unwrap();
        assert_eq!(parsed.scheme(), "https");
        assert_eq!(parsed.host_str(), Some("examplebucket.s3.amazonaws.com"));
        assert_eq!(parsed.path(), "/test.txt");
        let q = query_of_url(&url);
        let credential = [
            "AKIA",
            "IOSFODNN7",
            "EXAMPLE",
            "/20130524/us-east-1/s3/aws4_request",
        ]
        .concat();
        let expected: BTreeMap<String, String> = [
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
            ("X-Amz-Credential", credential.as_str()),
            ("X-Amz-Date", "20130524T000000Z"),
            ("X-Amz-Expires", "86400"),
            ("X-Amz-SignedHeaders", "host"),
            (
                "X-Amz-Signature",
                "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404",
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        assert!(q == expected, "signature differente du vecteur d'AWS");
    }

    #[test]
    fn presigned_part_url_expires_in_15_min_and_targets_one_part() {
        let s3 = S3::new(false, ips(&["93.184.216.34"]));
        let b = bucket("https://s3.example.com", true);
        let url = s3.presign_part(&b, KEY, "up-1", 3).unwrap();
        let q = query_of_url(&text(&url));
        assert_eq!(q["X-Amz-Expires"], "900");
        assert_eq!(q["partNumber"], "3");
        assert_eq!(q["uploadId"], "up-1");
        assert!(q.contains_key("X-Amz-Signature"));
        let parsed = Url::parse(&text(&url)).unwrap();
        assert_eq!(parsed.path(), "/ciphera-it/org-a/ciphera/k");
        // Numero hors de 1..=MAX_PARTS, identifiant vide ou trop long :
        // refuses.
        for (part, id) in [
            (0, "up-1".to_owned()),
            (backups::MAX_PARTS + 1, "up-1".to_owned()),
            (1, String::new()),
            (1, "u".repeat(MAX_UPLOAD_ID_LEN + 1)),
        ] {
            assert_eq!(
                s3.presign_part(&b, KEY, &id, part).unwrap_err(),
                S3Error::Invalid
            );
        }
        // Lecture : 60 min.
        let get = s3.presign_get(&b, KEY).unwrap();
        assert_eq!(query_of_url(&text(&get))["X-Amz-Expires"], "3600");
        // Debug reduit au schema et a l'hote.
        let shown = format!("{url:?} {get:?}");
        assert!(!shown.contains("X-Amz"), "signature visible dans Debug");
        assert!(shown.contains("s3.example.com"), "hote absent de Debug");
    }

    #[test]
    fn path_style_and_virtual_host_urls() {
        let s3 = S3::new(false, ips(&["93.184.216.34"]));
        let url = |b: &Bucket| {
            let u = Url::parse(&text(&s3.presign_get(b, KEY).unwrap())).unwrap();
            format!("{}://{}{}", u.scheme(), u.host_str().unwrap(), u.path())
        };
        assert_eq!(
            url(&bucket("https://s3.example.com", true)),
            "https://s3.example.com/ciphera-it/org-a/ciphera/k"
        );
        assert_eq!(
            url(&bucket("https://s3.example.com", false)),
            "https://ciphera-it.s3.example.com/org-a/ciphera/k"
        );
        // Chemin de l'endpoint garde (prereglage Supabase).
        assert_eq!(
            url(&bucket(
                "https://abcdefghijklmnopqrst.supabase.co/storage/v1/s3",
                true
            )),
            "https://abcdefghijklmnopqrst.supabase.co/storage/v1/s3/ciphera-it/org-a/ciphera/k"
        );
        // Une IP litterale n'a pas de sous-domaine : style de chemin force.
        assert_eq!(
            url(&bucket("https://[2001:db8::1]:9000", false)),
            "https://[2001:db8::1]/ciphera-it/org-a/ciphera/k"
        );
    }

    /// Chaque URL rendue a un noeud passe `PresignedUrl::new` et
    /// `checked` : IPv6 litterale, chemin Supabase, reseau prive, et les
    /// maxima (cle d'acces de 128, bucket de 63, prefixe de 128, endpoint
    /// de 255, identifiant d'envoi de `MAX_UPLOAD_ID_LEN` caracteres a
    /// encoder).
    #[test]
    fn presigned_urls_pass_the_proto_check() {
        let key = |b: &Bucket| {
            backups::object_key(
                &b.prefix,
                ServerId(Uuid::new_v4()),
                Uuid::new_v4(),
                Uuid::new_v4(),
            )
        };
        let all = |s3: &S3, b: &Bucket, id: &str| {
            let k = key(b);
            vec![
                s3.presign_part(b, &k, id, 1).unwrap(),
                s3.presign_part(b, &k, id, backups::MAX_PARTS).unwrap(),
                s3.presign_get(b, &k).unwrap(),
            ]
        };
        let public = S3::new(false, ips(&["93.184.216.34"]));
        for endpoint in [
            "https://s3.example.com",
            "https://[2001:db8::1]:9000",
            "https://abcdefghijklmnopqrst.supabase.co/storage/v1/s3",
        ] {
            for path_style in [true, false] {
                for url in all(&public, &bucket(endpoint, path_style), "up-1") {
                    assert!(url.checked(false).is_ok(), "URL publique refusee");
                }
            }
        }
        // Reseau prive : seulement pour un travail qui l'admet.
        let private = S3::new(true, ips(&["10.0.0.5"]));
        for url in all(&private, &bucket("http://10.0.0.5:9000", true), "up-1") {
            assert!(url.checked(true).is_ok(), "URL privee refusee");
            assert!(url.checked(false).is_err(), "URL privee admise");
        }
        // Maxima, tous caracteres a encoder.
        let label = |c: char| c.to_string().repeat(63);
        let host = format!("{}.{}.{}.example.com", label('a'), label('b'), label('c'));
        let base = format!("https://{host}:65535/");
        let endpoint = format!(
            "{base}{}",
            "p".repeat(backups::MAX_ENDPOINT_LEN - base.len())
        );
        assert_eq!(endpoint.len(), backups::MAX_ENDPOINT_LEN);
        let segment = "x".repeat(63);
        let prefix = format!("{segment}/{segment}/");
        let mut b = bucket(&endpoint, true);
        b.name = "b".repeat(63);
        b.region = "r".repeat(32);
        b.prefix = prefix;
        assert_eq!(b.prefix.len(), backups::MAX_PREFIX_LEN);
        b.credentials.access_key = Zeroizing::new("%+/=&?#!".repeat(16));
        assert_eq!(b.credentials.access_key.len(), 128);
        let id = "%+/=&?#!".repeat(MAX_UPLOAD_ID_LEN / 8);
        assert_eq!(id.len(), MAX_UPLOAD_ID_LEN);
        for url in all(&public, &b, &id) {
            assert!(url.checked(false).is_ok(), "URL maximale refusee");
        }
        // Un identifiant plus long est refuse avant la signature.
        let k = key(&b);
        assert_eq!(
            public
                .presign_part(&b, &k, &format!("{id}%"), 1)
                .unwrap_err(),
            S3Error::Invalid
        );
    }

    // --- cles ---------------------------------------------------------------

    #[tokio::test]
    async fn keys_outside_the_root_or_with_dot_segments_are_refused() {
        let (fake, port) = Fake::start(vec![]).await;
        let s3 = loopback();
        let b = fake_bucket(port);
        let parts = [PartEtag {
            part: 1,
            etag: "\"a\"".into(),
        }];
        for bad in [
            "",
            "k",
            "ciphera/k",
            "org-a/k",
            "org-b/ciphera/k",
            "org-a/ciphera/",
            "org-a/ciphera/../k",
            "org-a/ciphera/./k",
            "org-a/ciphera/a/..",
            "org-a/ciphera/a//b",
            "org-a/ciphera/a/",
            "org-a/ciphera/a\u{7}",
        ] {
            assert_eq!(s3.head(&b, bad).await.unwrap_err(), S3Error::Invalid);
            assert_eq!(s3.delete(&b, bad).await.unwrap_err(), S3Error::Invalid);
            assert_eq!(
                s3.create_multipart(&b, bad).await.unwrap_err(),
                S3Error::Invalid
            );
            assert_eq!(
                s3.complete_multipart(&b, bad, "up", &parts)
                    .await
                    .unwrap_err(),
                S3Error::Invalid
            );
            assert_eq!(
                s3.abort_multipart(&b, bad, "up").await.unwrap_err(),
                S3Error::Invalid
            );
            assert_eq!(
                s3.presign_part(&b, bad, "up", 1).unwrap_err(),
                S3Error::Invalid
            );
            assert_eq!(s3.presign_get(&b, bad).unwrap_err(), S3Error::Invalid);
        }
        assert!(fake.seen().is_empty(), "aucun appel pour une cle refusee");
    }

    // --- requetes -----------------------------------------------------------

    #[tokio::test]
    async fn test_puts_heads_and_deletes_a_probe() {
        let (fake, port) = Fake::start(vec![
            reply(200).header("etag", "\"abc\""),
            reply(200)
                .header("etag", "\"abc\"")
                .header("content-length", "7"),
            reply(204),
        ])
        .await;
        let b = fake_bucket(port);
        loopback().test(&b).await.unwrap();
        let seen = fake.seen();
        let methods: Vec<&Method> = seen.iter().map(|s| &s.method).collect();
        assert_eq!(methods, [&Method::PUT, &Method::HEAD, &Method::DELETE]);
        let path = &seen[0].path;
        let hex = path
            .strip_prefix("/ciphera-it/org-a/ciphera/.test-")
            .expect("objet de test sous <prefixe>ciphera/");
        assert!(is_hex(hex, 16));
        assert!(seen.iter().all(|s| &s.path == path));
        assert!(seen.iter().all(|s| s.query.contains_key("X-Amz-Signature")));
        // Requetes du plan de controle : 15 min de validite.
        assert!(seen.iter().all(|s| s.query["X-Amz-Expires"] == "900"));
        assert!(!seen[0].body.is_empty());
    }

    #[tokio::test]
    async fn probe_is_deleted_even_when_head_fails() {
        let (fake, port) = Fake::start(vec![reply(200), reply(500), reply(204)]).await;
        let e = loopback().test(&fake_bucket(port)).await.unwrap_err();
        assert_eq!(e, S3Error::Unreachable);
        assert_eq!(fake.seen().last().unwrap().method, Method::DELETE);
    }

    fn etags(list: &[(u16, &str)]) -> Vec<PartEtag> {
        list.iter()
            .map(|(part, etag)| PartEtag {
                part: *part,
                etag: (*etag).to_owned(),
            })
            .collect()
    }

    #[tokio::test]
    async fn multipart_round_trip_with_the_fake() {
        let created = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><InitiateMultipartUploadResult xmlns=\"{NS}\">\
             <Bucket>ciphera-it</Bucket><Key>org-a/ciphera/k</Key><UploadId>up-42</UploadId>\
             </InitiateMultipartUploadResult>"
        );
        let completed = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CompleteMultipartUploadResult xmlns=\"{NS}\">\
             <Location>x</Location><Bucket>ciphera-it</Bucket><Key>org-a/ciphera/k</Key>\
             <ETag>\"e-2\"</ETag></CompleteMultipartUploadResult>"
        );
        let (fake, port) = Fake::start(vec![
            reply(200).body(created),
            reply(200).body(completed),
            reply(204),
            reply(404),
        ])
        .await;
        let s3 = loopback();
        let b = fake_bucket(port);
        let id = s3.create_multipart(&b, KEY).await.unwrap();
        assert_eq!(id.as_str(), "up-42");
        s3.complete_multipart(&b, KEY, &id, &etags(&[(1, "\"a\""), (2, "\"b\"")]))
            .await
            .unwrap();
        s3.abort_multipart(&b, KEY, &id).await.unwrap();
        // Envoi deja abandonne : 404, pas une erreur.
        s3.abort_multipart(&b, KEY, &id).await.unwrap();
        let seen = fake.seen();
        assert_eq!(seen[0].method, Method::POST);
        assert!(seen[0].query.contains_key("uploads"));
        assert_eq!(seen[1].method, Method::POST);
        assert_eq!(seen[1].query["uploadId"], "up-42");
        let body = String::from_utf8(seen[1].body.clone()).unwrap();
        assert!(body.contains("<PartNumber>1</PartNumber>"), "partie 1");
        assert!(body.contains("<PartNumber>2</PartNumber>"), "partie 2");
        assert_eq!(seen[2].method, Method::DELETE);
        assert_eq!(seen[2].query["uploadId"], "up-42");
    }

    #[tokio::test]
    async fn complete_refuses_bad_parts_and_200_errors() {
        let (fake, port) = Fake::start(vec![
            // AWS peut repondre 200 avec une erreur dans le corps.
            reply(200).body(error_xml("InternalError", "x")),
        ])
        .await;
        let s3 = loopback();
        let b = fake_bucket(port);
        let long = "e".repeat(MAX_ETAG_LEN + 1);
        for parts in [
            etags(&[]),
            etags(&[(2, "\"a\"")]),
            etags(&[(1, "\"a\""), (3, "\"b\"")]),
            etags(&[(1, "\"a\""), (1, "\"b\"")]),
            etags(&[(1, "")]),
            etags(&[(1, long.as_str())]),
        ] {
            assert_eq!(
                s3.complete_multipart(&b, KEY, "up", &parts)
                    .await
                    .unwrap_err(),
                S3Error::Invalid
            );
        }
        assert!(fake.seen().is_empty(), "parties refusees avant tout appel");
        assert!(
            s3.complete_multipart(&b, KEY, "up", &etags(&[(1, "\"a\"")]))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn head_reads_size_and_etag_and_missing_is_none() {
        let (_fake, port) = Fake::start(vec![
            reply(200)
                .header("etag", "\"d41d8cd9-3\"")
                .header("content-length", "12345"),
            reply(404),
            reply(204),
            reply(404),
        ])
        .await;
        let s3 = loopback();
        let b = fake_bucket(port);
        assert_eq!(
            s3.head(&b, KEY).await.unwrap(),
            Some((12345, "\"d41d8cd9-3\"".to_owned()))
        );
        assert_eq!(s3.head(&b, KEY).await.unwrap(), None);
        s3.delete(&b, KEY).await.unwrap();
        s3.delete(&b, KEY).await.unwrap();
    }

    #[tokio::test]
    async fn redirect_is_not_followed() {
        let (fake, port) = Fake::start(vec![reply(307).header("location", "/elsewhere")]).await;
        let e = loopback().head(&fake_bucket(port), KEY).await.unwrap_err();
        assert_eq!(e, S3Error::Invalid);
        let seen = fake.seen();
        assert_eq!(
            seen.len(),
            1,
            "la cible de la redirection n'est pas appelee"
        );
        assert!(seen.iter().all(|s| s.path != "/elsewhere"));
    }

    #[tokio::test]
    async fn private_resolution_is_refused() {
        let (fake, port) = Fake::start(vec![]).await;
        let endpoint = format!("https://s3.test:{port}");
        // Bouclage : jamais, meme avec les adresses privees admises.
        for allow_private in [false, true] {
            let s3 = S3::new(allow_private, ips(&["127.0.0.1"]));
            let e = s3.head(&bucket(&endpoint, true), KEY).await.unwrap_err();
            assert_eq!(e, S3Error::Refused(EndpointError::Private));
        }
        // Privee : seulement avec le reglage.
        let s3 = S3::new(false, ips(&["10.0.0.5"]));
        let e = s3.head(&bucket(&endpoint, true), KEY).await.unwrap_err();
        assert_eq!(e, S3Error::Refused(EndpointError::Private));
        // Resolution vide : injoignable.
        let s3 = S3::new(false, ips(&[]));
        let e = s3.head(&bucket(&endpoint, true), KEY).await.unwrap_err();
        assert_eq!(e, S3Error::Unreachable);
        assert!(fake.seen().is_empty());
    }

    #[tokio::test]
    async fn mixed_public_and_loopback_resolution_is_refused() {
        let (fake, port) = Fake::start(vec![]).await;
        let endpoint = format!("https://s3.test:{port}");
        for (allow_private, list) in [
            (true, &["93.184.216.34", "127.0.0.1"][..]),
            (true, &["93.184.216.34", "::ffff:127.0.0.1"][..]),
            (true, &["93.184.216.34", "169.254.169.254"][..]),
            (false, &["93.184.216.34", "10.0.0.5"][..]),
            (true, &["93.184.216.34", "2002:7f00:1::"][..]),
        ] {
            let s3 = S3::new(allow_private, ips(list));
            let e = s3.head(&bucket(&endpoint, true), KEY).await.unwrap_err();
            assert_eq!(e, S3Error::Refused(EndpointError::Private), "{list:?}");
        }
        assert!(fake.seen().is_empty());
    }

    #[tokio::test]
    async fn http_endpoint_must_resolve_to_private_addresses() {
        // `http` : refuse sans le reglage, et vers une adresse publique.
        let b = bucket("http://s3.test:9000", true);
        let s3 = S3::new(false, ips(&["10.0.0.5"]));
        assert_eq!(
            s3.head(&b, KEY).await.unwrap_err(),
            S3Error::Refused(EndpointError::Scheme)
        );
        let s3 = S3::new(true, ips(&["10.0.0.5", "93.184.216.34"]));
        assert_eq!(
            s3.head(&b, KEY).await.unwrap_err(),
            S3Error::Refused(EndpointError::Scheme)
        );
        // Endpoint enregistre sous un autre reglage : revalide.
        let s3 = S3::new(false, ips(&["93.184.216.34"]));
        assert!(matches!(
            s3.presign_get(&b, KEY).unwrap_err(),
            S3Error::Refused(_)
        ));
    }

    #[tokio::test]
    async fn error_body_never_reaches_logs_or_errors() {
        let marker = format!("marqueur-{}", random_hex(8));
        let (_fake, port) = Fake::start(vec![
            reply(500).body(error_xml("InternalError", &marker)),
            reply(403).body(error_xml("AccessDenied", &marker)),
            reply(400).body(error_xml(&marker, &marker)),
        ])
        .await;
        let (logs, _guard) = capture();
        let s3 = loopback();
        let b = fake_bucket(port);
        let mut shown = String::new();
        for _ in 0..3 {
            let e = s3.create_multipart(&b, KEY).await.unwrap_err();
            shown.push_str(&format!("{e} {e:?} "));
        }
        assert!(!shown.contains(&marker), "corps rendu dans une erreur");
        assert!(!logs.text().contains(&marker), "corps journalise");
    }

    #[tokio::test]
    async fn denied_and_missing_bucket_are_distinguished() {
        let (_fake, port) = Fake::start(vec![
            reply(403),
            reply(404).body(error_xml("NoSuchBucket", "x")),
            reply(400).body(error_xml("InvalidAccessKeyId", "x")),
            reply(400).body(error_xml("SignatureDoesNotMatch", "x")),
            reply(503),
            reply(400),
            reply(403).body(error_xml("AccessDenied", "Access Denied")),
        ])
        .await;
        let s3 = loopback();
        let b = fake_bucket(port);
        let mut got = vec![];
        for _ in 0..7 {
            got.push(s3.create_multipart(&b, KEY).await.unwrap_err());
        }
        assert_eq!(
            got,
            [
                S3Error::Denied,
                S3Error::NoSuchBucket,
                S3Error::Denied,
                S3Error::Denied,
                S3Error::Unreachable,
                S3Error::Invalid,
                S3Error::Denied,
            ]
        );
    }

    #[tokio::test]
    async fn expired_requests_are_not_denied() {
        let (_fake, port) = Fake::start(vec![
            reply(403).body(error_xml("RequestTimeTooSkewed", "x")),
            reply(403).body(error_xml("AccessDenied", "Request has expired")),
            reply(400).body(error_xml("ExpiredToken", "x")),
            reply(403).body(error_xml("RequestExpired", "x")),
        ])
        .await;
        let s3 = loopback();
        let b = fake_bucket(port);
        for _ in 0..4 {
            let e = s3.create_multipart(&b, KEY).await.unwrap_err();
            assert_eq!(e, S3Error::Expired);
            assert_eq!(
                e.to_string(),
                "requete expiree : horloge du plan de controle a verifier"
            );
        }
        assert!(matches!(
            BackupError::from(S3Error::Expired),
            BackupError::DestinationUnreachable
        ));
    }

    fn list_xml(keys: &[String], truncated: bool) -> String {
        let contents: String = keys
            .iter()
            .map(|k| format!("<Contents><Key>{k}</Key><Size>1</Size></Contents>"))
            .collect();
        let token = if truncated {
            "<NextContinuationToken>tok</NextContinuationToken>"
        } else {
            ""
        };
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult xmlns=\"{NS}\">\
             <Name>ciphera-it</Name><KeyCount>{}</KeyCount><IsTruncated>{truncated}</IsTruncated>\
             {token}{contents}</ListBucketResult>",
            keys.len()
        )
    }

    fn deleted_xml(failed: &[(&str, &str)]) -> String {
        let errors: String = failed
            .iter()
            .map(|(key, code)| {
                format!("<Error><Key>{key}</Key><Code>{code}</Code><Message>x</Message></Error>")
            })
            .collect();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><DeleteResult xmlns=\"{NS}\">{errors}</DeleteResult>"
        )
    }

    /// `n` cles d'objets d'un serveur (un jeu chacune).
    fn server_keys(b: &Bucket, server: ServerId, n: usize) -> Vec<String> {
        (0..n)
            .map(|_| backups::object_key(&b.prefix, server, Uuid::new_v4(), Uuid::new_v4()))
            .collect()
    }

    const NONE: Purge = Purge {
        deleted: 0,
        error: None,
    };

    #[tokio::test]
    async fn delete_server_is_bounded_and_typed() {
        let (fake, port) = Fake::start(vec![]).await;
        let b = fake_bucket(port);
        let server = ServerId(Uuid::new_v4());
        let keys = server_keys(&b, server, 7);
        fake.replies.lock().unwrap().extend([
            reply(200).body(list_xml(&keys, true)),
            reply(200).body(deleted_xml(&[])),
        ]);
        let s3 = loopback();
        assert_eq!(
            s3.delete_server(&b, server, 5).await,
            Purge {
                deleted: 5,
                error: None
            }
        );
        let seen = fake.seen();
        assert_eq!(seen.len(), 2, "un listage, une suppression, pas plus");
        assert_eq!(seen[0].method, Method::GET);
        assert_eq!(seen[0].query["max-keys"], "5");
        assert_eq!(
            seen[0].query["prefix"],
            format!("org-a/ciphera/{}/", server.0.simple())
        );
        assert_eq!(seen[1].method, Method::POST);
        assert!(seen[1].query.contains_key("delete"));
        assert!(seen[1].headers.contains_key("content-md5"));
        let body = String::from_utf8(seen[1].body.clone()).unwrap();
        assert_eq!(body.matches("<Key>").count(), 5, "cinq cles envoyees");
        // Rien a faire : aucun appel.
        assert_eq!(s3.delete_server(&b, server, 0).await, NONE);
        assert_eq!(fake.seen().len(), 2);
    }

    #[tokio::test]
    async fn delete_set_lists_only_the_set() {
        let (fake, port) = Fake::start(vec![]).await;
        let b = fake_bucket(port);
        let server = ServerId(Uuid::new_v4());
        let set = Uuid::new_v4();
        let keys: Vec<String> = (0..3)
            .map(|_| backups::object_key(&b.prefix, server, set, Uuid::new_v4()))
            .collect();
        fake.replies.lock().unwrap().extend([
            reply(200).body(list_xml(&keys, false)),
            reply(200).body(deleted_xml(&[])),
        ]);
        let got = loopback().delete_set(&b, server, set, 100).await;
        assert_eq!(
            got,
            Purge {
                deleted: 3,
                error: None
            }
        );
        let seen = fake.seen();
        assert_eq!(
            seen[0].query["prefix"],
            format!("org-a/ciphera/{}/{}/", server.0.simple(), set.simple())
        );
        // Une cle d'un autre jeu du meme serveur, listee par erreur : refusee.
        let other = backups::object_key(&b.prefix, server, Uuid::new_v4(), Uuid::new_v4());
        fake.replies
            .lock()
            .unwrap()
            .push_back(reply(200).body(list_xml(&[other], false)));
        let got = loopback().delete_set(&b, server, set, 100).await;
        assert_eq!(
            got,
            Purge {
                deleted: 0,
                error: Some(S3Error::Invalid)
            }
        );
        assert_eq!(fake.seen().len(), 3, "aucune suppression");
    }

    #[tokio::test]
    async fn listed_key_of_another_server_or_shape_is_invalid() {
        let (fake, port) = Fake::start(vec![]).await;
        let b = fake_bucket(port);
        let server = ServerId(Uuid::new_v4());
        let hex = server.0.simple().to_string();
        let good = server_keys(&b, server, 1).remove(0);
        let other = server_keys(&b, ServerId(Uuid::new_v4()), 1).remove(0);
        let id = || Uuid::new_v4().simple().to_string();
        let bad = [
            other,
            "org-a/autre".to_owned(),
            format!("org-a/ciphera/{hex}/x"),
            format!("org-a/ciphera/{hex}/{}/{}.txt", id(), id()),
            format!("org-a/ciphera/{hex}/{}/{}", id(), id()),
            format!(
                "org-a/ciphera/{hex}/{}/{}.cphb.zst.age",
                id().to_uppercase(),
                id()
            ),
            format!("org-a/ciphera/{hex}/{}/x/{}.cphb.zst.age", id(), id()),
            format!(
                "org-a/ciphera/{hex}/../{}/{}/{}.cphb.zst.age",
                id(),
                id(),
                id()
            ),
            format!("org-a/ciphera/{hex}/.test-0123456789abcdef"),
        ];
        let s3 = loopback();
        for (i, key) in bad.into_iter().enumerate() {
            let before = fake.seen().len();
            fake.replies
                .lock()
                .unwrap()
                .push_back(reply(200).body(list_xml(&[good.clone(), key], false)));
            let got = s3.delete_server(&b, server, 10).await;
            assert!(
                got == Purge {
                    deleted: 0,
                    error: Some(S3Error::Invalid)
                },
                "cle {i} acceptee"
            );
            assert_eq!(fake.seen().len(), before + 1, "cle {i} : suppression");
        }
    }

    /// Deux destinations du meme bucket, l'une sous le prefixe de l'autre :
    /// supprimer un serveur de A ne touche jamais aux objets de B.
    #[tokio::test]
    async fn nested_bucket_prefix_is_never_deleted() {
        let (fake, port) = Fake::start(vec![]).await;
        let a = fake_bucket(port);
        let server = ServerId(Uuid::new_v4());
        let mut b = fake_bucket(port);
        b.prefix = format!("org-a/ciphera/{}/", server.0.simple());
        assert!(backups::valid_prefix(&b.prefix));
        let of_b = server_keys(&b, ServerId(Uuid::new_v4()), 2);
        fake.replies
            .lock()
            .unwrap()
            .push_back(reply(200).body(list_xml(&of_b, false)));
        let got = loopback().delete_server(&a, server, 10).await;
        assert_eq!(
            got,
            Purge {
                deleted: 0,
                error: Some(S3Error::Invalid)
            }
        );
        assert_eq!(fake.seen().len(), 1, "aucune suppression");
    }

    #[tokio::test]
    async fn prefix_without_trailing_slash_is_refused() {
        let (fake, port) = Fake::start(vec![]).await;
        let mut b = fake_bucket(port);
        b.prefix = "org-a".into();
        let s3 = loopback();
        let server = ServerId(Uuid::new_v4());
        assert_eq!(
            s3.delete_server(&b, server, 10).await,
            Purge {
                deleted: 0,
                error: Some(S3Error::Invalid)
            }
        );
        assert_eq!(
            s3.delete_set(&b, server, Uuid::new_v4(), 10).await.error,
            Some(S3Error::Invalid)
        );
        assert_eq!(
            s3.head(&b, "org-aciphera/k").await.unwrap_err(),
            S3Error::Invalid
        );
        assert!(fake.seen().is_empty());
    }

    #[tokio::test]
    async fn partial_delete_keeps_the_count() {
        let (fake, port) = Fake::start(vec![]).await;
        let b = fake_bucket(port);
        let server = ServerId(Uuid::new_v4());
        let keys = server_keys(&b, server, 5);
        // Une cle refusee dans le lot : quatre supprimees, erreur rendue.
        fake.replies.lock().unwrap().extend([
            reply(200).body(list_xml(&keys, false)),
            reply(200).body(deleted_xml(&[(keys[2].as_str(), "AccessDenied")])),
        ]);
        let s3 = loopback();
        assert_eq!(
            s3.delete_server(&b, server, 10).await,
            Purge {
                deleted: 4,
                error: Some(S3Error::Denied)
            }
        );
        // Premier lot supprime, second listage en echec : le compte reste.
        fake.replies.lock().unwrap().extend([
            reply(200).body(list_xml(&keys[..3], true)),
            reply(200).body(deleted_xml(&[])),
            reply(500),
        ]);
        assert_eq!(
            s3.delete_server(&b, server, 10).await,
            Purge {
                deleted: 3,
                error: Some(S3Error::Unreachable)
            }
        );
        let seen = fake.seen();
        assert_eq!(seen.len(), 5);
        assert_eq!(seen[4].query["continuation-token"], "tok");
    }

    #[tokio::test]
    async fn list_body_over_1_mib_is_invalid() {
        let big = vec![b' '; MAX_LIST_BYTES + 1];
        let (fake, port) = Fake::start(vec![reply(200).body(big)]).await;
        let got = loopback()
            .delete_server(&fake_bucket(port), ServerId(Uuid::new_v4()), 10)
            .await;
        assert_eq!(got.error, Some(S3Error::Invalid));
        assert_eq!(fake.seen().len(), 1);
        // Une reponse ordinaire est bornee a 64 Kio.
        let created = vec![b' '; MAX_RESPONSE_BYTES + 1];
        let (_fake, port) = Fake::start(vec![reply(200).body(created)]).await;
        let e = loopback()
            .create_multipart(&fake_bucket(port), KEY)
            .await
            .unwrap_err();
        assert_eq!(e, S3Error::Invalid);
    }

    #[tokio::test]
    async fn reqwest_errors_never_carry_the_signature() {
        // Serveur qui accepte et ne repond jamais : delai depasse.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut held = vec![];
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        let (logs, _guard) = capture();
        let s3 = loopback().with_timeout(Duration::from_millis(300));
        let b = fake_bucket(port);
        let e = s3.head(&b, KEY).await.unwrap_err();
        assert_eq!(e, S3Error::Unreachable);
        let shown = format!("{e} {e:?} {}", logs.text());
        let markers = [
            "X-Amz-Signature",
            "X-Amz-Credential",
            b.credentials.access_key.as_str(),
        ];
        for (i, marker) in markers.iter().enumerate() {
            assert!(!shown.contains(marker), "marqueur {i} present");
        }
    }

    /// Variable qui lance le corps du test dans un processus enfant (le
    /// proxy de l'environnement y est pose avant tout fil).
    const PROXY_CHILD: &str = "CIPHERA_TEST_S3_PROXY_CHILD";

    #[test]
    fn proxy_environment_is_ignored() {
        if std::env::var_os(PROXY_CHILD).is_some() {
            return proxy_child();
        }
        // Faux proxy : compte les connexions et les ferme.
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        std::thread::spawn(move || {
            for socket in proxy.incoming() {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(socket);
            }
        });
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "domain::backups::s3::tests::proxy_environment_is_ignored",
                "--exact",
                "--test-threads=1",
            ])
            .env(PROXY_CHILD, "1")
            .env("HTTP_PROXY", &proxy_url)
            .env("HTTPS_PROXY", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("https_proxy", &proxy_url)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        // Une seule connexion : celle du client temoin, sans `no_proxy`.
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    fn proxy_child() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (fake, port) = Fake::start(vec![
                reply(200)
                    .header("etag", "\"a\"")
                    .header("content-length", "1"),
            ])
            .await;
            // Temoin : un client ordinaire passe bien par le proxy.
            let witness = reqwest::Client::builder()
                .tls_backend_preconfigured(tls_config().unwrap())
                .resolve("s3.test", SocketAddr::from(([127, 0, 0, 1], port)))
                .build()
                .unwrap();
            assert!(
                witness
                    .get(format!("http://s3.test:{port}/"))
                    .send()
                    .await
                    .is_err()
            );
            let got = loopback()
                .head(&fake_bucket(port), "org-a/ciphera/k")
                .await
                .unwrap();
            assert_eq!(got, Some((1, "\"a\"".to_owned())));
            assert_eq!(fake.seen().len(), 1);
        });
    }
}
