//! Version et mises a jour de Ciphera :
//! - `GET /api/system/version` (administrateur) : version installee et,
//!   si la verification est active, derniere version publiee. Active par
//!   defaut (decision du 2026-12-04) ; coupee par l'interrupteur de
//!   Parametres › General (`instance.update_check`) ou par
//!   `CIPHERA_UPDATE_CHECK=0`, prioritaire sur l'interrupteur (un
//!   administrateur systeme qui l'a coupee ne la voit pas se rallumer).
//!   Coupee : rien n'est contacte, aucune version en cache n'est rendue
//!   (`update_check_off`). Derniere version lue dans `<CIPHERA_RELEASE_BASE_URL>/releases/latest.json`
//!   (`{ "version": "vX.Y.Z", "changelog_url": "https://…" }`) et sa
//!   signature `latest.json.minisig`. Deux simples requetes GET, sans aucune
//!   donnee de l'instance (ni identifiant, ni version dans l'agent
//!   utilisateur) : aucune telemetrie. Le fichier n'est utilise qu'apres
//!   verification (`shared::latest` : cle integree, commentaire de confiance
//!   `ciphera-latest version=… issued=… expires=…`, meme version) ; sinon il
//!   est ignore et l'echec journalise. Echeance passee : la version reste
//!   affichee, avec `latest_expired` (le panneau avertit que la mise a jour
//!   ne peut pas etre garantie). Resultat garde en memoire 6 h (15 min apres
//!   un echec) ;
//! - `POST /api/system/update { version, password }` (proprietaire, CSRF,
//!   re-authentification par mot de passe) : refuse une version inferieure
//!   ou egale a la version installee, puis ecrit de facon atomique
//!   `<data_dir>/update-request.json` (version, date, HMAC avec la cle
//!   `<config_dir>/update-hmac.key`, `root:ciphera 0640`, propre aux
//!   demandes : ni l'identite age ni aucun autre secret). Cle absente
//!   (installation anterieure) : 503 `updates_unavailable`, l'updater la cree
//!   a son prochain passage. Le fichier appartient au compte
//!   `ciphera` (0600, dossier 0700) : seuls `ciphera` et root le lisent.
//!   `ciphera-updater.path` declenche alors l'updater (root), qui reverifie
//!   tout (HMAC, version, minisign, SHA-256) avant d'installer. Le fichier
//!   n'est lu que dans `/var/lib/ciphera` (`shared::update::REQUEST_DIR`) :
//!   avec un autre `CIPHERA_DATA_DIR`, 503 `updates_unavailable`. En cas
//!   d'echec, l'updater revient a la version et a la base d'avant : la
//!   reponse le dit (`notice`) ;
//! - avancement (`update_status` de `GET /api/system/version`, et
//!   `GET /api/system/update-status`, administrateur, lecture locale
//!   seulement) : `/var/lib/ciphera/update-status.json`, ecrit par l'updater
//!   (root, `root:ciphera 0640`) a chaque etape. Le dossier appartient au
//!   compte `ciphera` : le fichier est une donnee non fiable (taille bornee,
//!   lecture stricte, `detail` nettoye), rapprochee de la derniere demande
//!   journalisee (`system.update.request`, qui garde la version et la date
//!   signee `requested_at`) : autre version, autre date de demande (egalite
//!   exigee), etape dans le futur ou plus de mise a jour depuis 35 min :
//!   ignore. `failed` : le retour arriere n'a pas abouti, intervention
//!   necessaire.

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use api_types::system::{
    RequestUpdate, SystemUpdateStatus, SystemVersion, UpdateProgress, UpdateRequested, UpdateStep,
};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use shared::error::ApiError;
use shared::latest::{MAX_LATEST_BYTES, embedded_pubkeys, verify_latest};
use shared::update::status::{STATUS_FILE, UpdateState, UpdateStatus, read_status};
use shared::update::{
    KEY_FILE, KeyError, MAX_SKEW_SECS, REQUEST_FILE, UpdateRequest, Version, load_key,
};

use crate::auth::{internal, rate_limit};
use crate::http::client_ip::ClientIp;
use crate::http::me::{Reauth, reauthenticate};
use crate::http::settings::{Admin, audit, owner_only};
use crate::state::AppState;

const MAX_BODY: usize = 8 * 1024;
/// Duree de validite de la derniere version lue.
const CHECK_TTL: Duration = Duration::from_secs(6 * 3600);
/// Delai avant un nouvel essai apres un echec.
const CHECK_RETRY: Duration = Duration::from_secs(15 * 60);
/// Avertissement renvoye avec une demande acceptee.
const NOTICE: &str = "Mise à jour demandée. Le panneau redémarre pendant l'opération. \
    En cas d'échec, Ciphera revient automatiquement à la version précédente et restaure \
    la base sauvegardée juste avant la mise à jour : les modifications faites pendant \
    la mise à jour (jusqu'à 60 s après le redémarrage) sont perdues.";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/system/version", get(version))
        .route("/api/system/update-status", get(update_status))
        .route("/api/system/update", post(request_update))
        .layer(DefaultBodyLimit::max(MAX_BODY))
}

/// Version de ce binaire (livree avec l'agent, le proxy et la CLI).
pub fn current_version() -> Version {
    Version::from_pkg(env!("CARGO_PKG_VERSION")).expect("version du paquet au format X.Y.Z")
}

/// Derniere version publiee, gardee en memoire, et cles de confiance qui
/// verifient `latest.json`.
#[derive(Clone)]
pub struct LatestRelease {
    cache: Arc<Mutex<Option<Cached>>>,
    pubkeys: Arc<Vec<String>>,
}

impl Default for LatestRelease {
    /// Cles integrees (`install/ciphera.pub`), celles de l'updater.
    fn default() -> Self {
        Self::with_pubkeys(embedded_pubkeys())
    }
}

#[derive(Clone)]
struct Cached {
    at: Instant,
    latest: Option<Latest>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Latest {
    version: Version,
    changelog_url: Option<String>,
    /// Echeance de la signature (secondes Unix).
    expires: u64,
}

impl LatestRelease {
    /// Autres cles de confiance (tests : releases signees par une cle
    /// jetable).
    pub fn with_pubkeys(pubkeys: Vec<String>) -> Self {
        LatestRelease {
            cache: Arc::default(),
            pubkeys: Arc::new(pubkeys),
        }
    }

    /// Oublie la version gardee en memoire (interrupteur du panneau modifie).
    pub fn clear(&self) {
        *self.cache.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    fn cached(&self) -> Option<Cached> {
        let guard = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        guard.clone().filter(|c| {
            let ttl = if c.latest.is_some() {
                CHECK_TTL
            } else {
                CHECK_RETRY
            };
            c.at.elapsed() < ttl
        })
    }

    async fn get(&self, base_url: &str, now: u64) -> Option<Latest> {
        if let Some(c) = self.cached() {
            return c.latest;
        }
        let latest = match fetch_latest(base_url, &self.pubkeys, now).await {
            Ok(l) => Some(l),
            Err(e) => {
                tracing::warn!("verification de la derniere version : {e}");
                None
            }
        };
        *self.cache.lock().unwrap_or_else(|p| p.into_inner()) = Some(Cached {
            at: Instant::now(),
            latest: latest.clone(),
        });
        latest
    }
}

async fn fetch_latest(base_url: &str, pubkeys: &[String], now: u64) -> Result<Latest, String> {
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .user_agent("ciphera")
        .build()
        .map_err(|e| e.to_string())?;
    let body = get_capped(&client, &format!("{base_url}/releases/latest.json")).await?;
    let sig = get_capped(&client, &format!("{base_url}/releases/latest.json.minisig")).await?;
    let sig = String::from_utf8(sig).map_err(|_| "latest.json.minisig : signature illisible")?;
    // Rien n'est utilise avant la verification (signature, commentaire de
    // confiance, version identique).
    let latest = verify_latest(pubkeys, &body, &sig, now).map_err(|e| e.to_string())?;
    // Lien affiche dans le panneau : https seulement, caracteres surs.
    let changelog_url = latest.changelog_url.filter(|u| {
        u.starts_with("https://")
            && u.len() <= 512
            && u.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b":/._-~#?=&%+".contains(&b))
    });
    Ok(Latest {
        version: latest.version,
        changelog_url,
        expires: latest.expires,
    })
}

/// `GET url`, corps de [`MAX_LATEST_BYTES`] octets au plus.
async fn get_capped(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let res = client
        .get(url)
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if !res.status().is_success() {
        return Err(format!("reponse {}", res.status().as_u16()));
    }
    if res
        .content_length()
        .is_some_and(|n| n > MAX_LATEST_BYTES as u64)
    {
        return Err("reponse trop longue".into());
    }
    read_capped(res, MAX_LATEST_BYTES).await
}

/// Verification active : permise par l'environnement (`CIPHERA_UPDATE_CHECK`
/// n'est pas a `0`, prioritaire) et interrupteur du panneau allume (active
/// par defaut, aussi sans instance configuree).
async fn check_enabled(state: &AppState) -> Result<bool, ApiError> {
    if !state.cfg.update_check {
        return Ok(false);
    }
    let on: Option<bool> = sqlx::query_scalar("SELECT update_check FROM instance LIMIT 1")
        .fetch_optional(&state.db)
        .await
        .map_err(|e| internal("lecture des parametres", e))?;
    Ok(on.unwrap_or(true))
}

/// `GET /api/system/version`
async fn version(State(state): State<AppState>, _auth: Admin) -> Result<Response, ApiError> {
    let now = state.clock.unix_secs() as u64;
    let enabled = check_enabled(&state).await?;
    // Coupee : rien n'est contacte, la version en cache n'est pas rendue.
    let latest = if enabled {
        state.releases.get(&state.cfg.release_base_url, now).await
    } else {
        None
    };
    let body = SystemVersion {
        current: current_version().to_string(),
        latest: latest.as_ref().map(|l| l.version.to_string()),
        latest_expired: latest.as_ref().is_some_and(|l| now >= l.expires),
        changelog_url: latest.and_then(|l| l.changelog_url),
        update_check_off: !enabled,
        update_status: progress(&state, now).await?,
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

/// Delai au-dela duquel une etape non finale est perimee : l'updater tourne
/// 30 min au plus (`TimeoutStartSec=30min`), plus une marge.
const STATUS_STALE_SECS: u64 = 35 * 60;

/// `status` retenu s'il correspond a la derniere demande : meme version,
/// meme date de demande (`requested_at` signe, recopie par l'updater ; une
/// nouvelle demande ne reprend jamais l'issue de la precedente), etape pas
/// dans le futur et de moins de [`STATUS_STALE_SECS`].
fn relevant(
    status: UpdateStatus,
    version: &str,
    requested_at: u64,
    now: u64,
) -> Option<UpdateStatus> {
    let fits = status.version == version
        && status.requested_at == requested_at
        && status.at <= now.saturating_add(MAX_SKEW_SECS)
        && now.saturating_sub(status.at) <= STATUS_STALE_SECS;
    fits.then_some(status)
}

fn step(state: UpdateState) -> UpdateStep {
    match state {
        UpdateState::Requested => UpdateStep::Requested,
        UpdateState::Downloading => UpdateStep::Downloading,
        UpdateState::Verifying => UpdateStep::Verifying,
        UpdateState::BackingUp => UpdateStep::BackingUp,
        UpdateState::Installing => UpdateStep::Installing,
        UpdateState::Restarting => UpdateStep::Restarting,
        UpdateState::Stabilizing => UpdateStep::Stabilizing,
        UpdateState::Done => UpdateStep::Done,
        UpdateState::RolledBack => UpdateStep::RolledBack,
        UpdateState::Refused => UpdateStep::Refused,
        UpdateState::Failed => UpdateStep::Failed,
    }
}

/// Avancement de la derniere demande du panneau (voir [`relevant`]).
async fn progress(state: &AppState, now: u64) -> Result<Option<UpdateProgress>, ApiError> {
    // Demandes journalisees avant `requested_at` : jamais rapprochees.
    let last: Option<(Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT detail->>'to', \
                CASE WHEN detail->>'requested_at' ~ '^[0-9]{1,15}$' \
                     THEN (detail->>'requested_at')::bigint END \
         FROM audit_events \
         WHERE action = 'system.update.request' ORDER BY at DESC, id DESC LIMIT 1",
    )
    .fetch_optional(&state.db)
    .await
    .map_err(|e| internal("derniere demande de mise a jour", e))?;
    let Some((Some(version), Some(requested_at))) = last else {
        return Ok(None);
    };
    let path = state.update_request_dir.join(STATUS_FILE);
    let status = tokio::task::spawn_blocking(move || read_status(&path))
        .await
        .map_err(|e| internal("avancement de la mise a jour", e))?;
    let requested_at = u64::try_from(requested_at).unwrap_or(0);
    Ok(status
        .and_then(|s| relevant(s, &version, requested_at, now))
        .map(|s| UpdateProgress {
            version: s.version,
            from: s.from,
            requested_at: s.requested_at,
            state: step(s.state),
            at: s.at,
            detail: Some(s.detail).filter(|d| !d.is_empty()),
        }))
}

/// `GET /api/system/update-status`
async fn update_status(State(state): State<AppState>, _auth: Admin) -> Result<Response, ApiError> {
    let now = state.clock.unix_secs() as u64;
    let body = SystemUpdateStatus {
        update_status: progress(&state, now).await?,
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

/// `POST /api/system/update`
async fn request_update(
    State(state): State<AppState>,
    auth: Admin,
    ClientIp(ip): ClientIp,
    input: Result<Json<RequestUpdate>, JsonRejection>,
) -> Result<Response, ApiError> {
    let actor = owner_only(&auth)?;
    if state.cfg.data_dir != state.update_request_dir {
        return Err(ApiError::new(
            503,
            "updates_unavailable",
            "Ciphera : mises à jour indisponibles avec ce répertoire de données \
             (CIPHERA_DATA_DIR). L'updater ne lit les demandes que dans /var/lib/ciphera ; \
             mettre à jour en ligne de commande (sudo ciphera-cli updater --version vX.Y.Z).",
        ));
    }
    let Json(input) =
        input.map_err(|_| ApiError::new(422, "validation_failed", "Requête invalide."))?;
    let version: Version = input.version.parse().map_err(|_| {
        ApiError::new(
            422,
            "validation_failed",
            "Version invalide (attendu vX.Y.Z).",
        )
    })?;
    let current = current_version();
    if version <= current {
        return Err(ApiError::new(
            422,
            "not_newer",
            format!(
                "La version {version} n'est pas supérieure à la version installée ({current})."
            ),
        ));
    }
    // Cle des demandes lue avant la re-authentification : sans elle, rien
    // n'est demande ni consomme.
    // Absente ou refusee (taille, droits, proprietaire : reste d'une creation
    // interrompue, par exemple) : 503 documente, pas 500.
    let key_path = state.cfg.config_dir.join(KEY_FILE);
    let shown = key_path.display().to_string();
    let key = tokio::task::spawn_blocking(move || load_key(&key_path))
        .await
        .map_err(|e| internal("cle des demandes de mise a jour", e))?
        .map_err(|e| match e {
            KeyError::Missing => ApiError::new(
                503,
                "updates_unavailable",
                format!(
                    "Ciphera : clé des demandes de mise à jour absente ({shown}). \
                     La créer avec sudo systemctl start ciphera-updater.service, puis réessayer."
                ),
            ),
            KeyError::Refused(why) => {
                tracing::warn!(
                    "cle des demandes de mise a jour refusee ({shown}) : {why} ; \
                     la supprimer (sudo rm {shown}) puis la recreer avec \
                     sudo systemctl start ciphera-updater.service"
                );
                ApiError::new(
                    503,
                    "updates_unavailable",
                    format!(
                        "Ciphera : clé des demandes de mise à jour invalide ({shown}). \
                         La supprimer, la recréer avec sudo systemctl start \
                         ciphera-updater.service, puis réessayer."
                    ),
                )
            }
            other => internal("cle des demandes de mise a jour", other),
        })?;
    let ip = ip.to_string();
    let attempt = match reauthenticate(
        &state,
        &auth.user,
        &ip,
        input.password,
        "system.update.failure",
    )
    .await?
    {
        Reauth::Verified(attempt, _) => attempt,
        Reauth::Limited(response) => return Ok(response),
    };

    // Date signee dans la demande, journalisee avec elle : l'avancement de
    // l'updater la recopie, le rapprochement se fait par egalite.
    let requested_at = state.clock.unix_secs() as u64;
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| internal("transaction", e))?;
    rate_limit::mark_mfa_success(&mut tx, attempt)
        .await
        .map_err(|e| internal("enregistrement de la tentative", e))?;
    audit(
        &mut tx,
        Some(actor),
        "system.update.request",
        json!({
            "ip": ip,
            "from": current.to_string(),
            "to": version.to_string(),
            "requested_at": requested_at,
        }),
    )
    .await?;
    let request = UpdateRequest::sign(version, requested_at, &key[..]);
    drop(key);
    let dir = state.cfg.data_dir.clone();
    tokio::task::spawn_blocking(move || write_request(&dir, &request))
        .await
        .map_err(|e| internal("demande de mise a jour", e))?
        .map_err(|e| internal("ecriture de la demande de mise a jour", e))?;
    if let Err(e) = tx.commit().await {
        let _ = std::fs::remove_file(state.cfg.data_dir.join(REQUEST_FILE));
        return Err(internal("transaction", e));
    }
    tracing::info!("mise a jour vers {version} demandee");
    Ok((
        StatusCode::ACCEPTED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(UpdateRequested {
            version: version.to_string(),
            notice: NOTICE.to_string(),
        }),
    )
        .into_response())
}

/// Ecriture atomique : fichier temporaire 0600 dans le meme dossier, donnees
/// sur disque, puis renommage (l'unite .path ne voit jamais de demande
/// partielle).
fn write_request(dir: &Path, request: &UpdateRequest) -> std::io::Result<()> {
    let tmp = dir.join(format!(".{REQUEST_FILE}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    file.write_all(request.to_json().as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, dir.join(REQUEST_FILE))
}

/// Corps de `res`, `max` octets au plus : lu par morceaux, abandonne des que
/// la limite est depassee (corps sans longueur annoncee, `chunked`).
async fn read_capped(mut res: reqwest::Response, max: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| e.without_url().to_string())? {
        if body.len() + chunk.len() > max {
            return Err("reponse trop longue".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn status(version: &str, state: UpdateState, at: u64) -> UpdateStatus {
        UpdateStatus {
            version: version.into(),
            from: "v0.1.0".into(),
            requested_at: 1_800_000_000,
            state,
            at,
            detail: String::new(),
        }
    }

    /// Rapprochement avec la derniere demande : meme version, meme date de
    /// demande (egalite), pas dans le futur, pas perimee.
    #[test]
    fn status_must_match_the_last_request() {
        let req = 1_800_000_000;
        let now = req + 60;
        let ok = status("v0.2.0", UpdateState::Installing, req + 30);
        assert!(relevant(ok.clone(), "v0.2.0", req, now).is_some());
        // Autre version que la demande.
        assert!(relevant(ok.clone(), "v0.3.0", req, now).is_none());
        // Issue d'une demande precedente, meme de quelques secondes : ignoree.
        assert!(relevant(ok.clone(), "v0.2.0", req + 1, now).is_none());
        assert!(relevant(ok, "v0.2.0", req - 1, now).is_none());
        // Dans le futur.
        let future = status("v0.2.0", UpdateState::Done, now + MAX_SKEW_SECS + 1);
        assert!(relevant(future, "v0.2.0", req, now).is_none());
        // Perime : plus rien depuis 35 min.
        let stalled = status("v0.2.0", UpdateState::BackingUp, req + 10);
        assert!(relevant(stalled.clone(), "v0.2.0", req, req + 10 + STATUS_STALE_SECS).is_some());
        assert!(relevant(stalled, "v0.2.0", req, req + 11 + STATUS_STALE_SECS).is_none());
    }

    #[tokio::test]
    async fn endless_chunked_body_is_cut_at_the_limit() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                        transfer-encoding: chunked\r\n\r\n";
            if sock.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            let chunk = format!("{:x}\r\n{}\r\n", 1024, "a".repeat(1024));
            while sock.write_all(chunk.as_bytes()).await.is_ok() {}
        });
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(
                rustls::ClientConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth(),
            )
            .build()
            .unwrap();
        let res = client.get(format!("http://{addr}/")).send().await.unwrap();
        let read = tokio::time::timeout(Duration::from_secs(5), read_capped(res, 4096))
            .await
            .expect("lecture bornee");
        assert_eq!(read.unwrap_err(), "reponse trop longue");
    }
}
