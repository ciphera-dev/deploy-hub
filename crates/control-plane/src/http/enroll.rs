//! Enrolement d'un agent distant : route publique `POST /v1/agents/enroll`
//! et ecoute reduite du port de l'acces direct.
//!
//! Route (hors `/api/` : ni session ni CSRF ; exemptee de la liste d'IP,
//! l'agent appelant depuis un serveur que la liste ne connait pas), dans cet
//! ordre :
//! 0. limite en memoire par IP (`public_limit::ENROLL_PER_IP` appels par
//!    minute, reussis ou non), avant toute lecture du corps : 429 ;
//! 1. corps JSON `{ token, csr_pem }` d'au plus 8 Kio (`DefaultBodyLimit`,
//!    applique pendant la lecture, avant l'analyse), champ inconnu refuse
//!    (400 ; 413 au-dela) ;
//! 2. budget d'echecs de l'instance (`public_limit::ENROLL_GLOBAL` echecs par
//!    minute, toutes adresses confondues ; un 503, panne de l'instance, n'y
//!    compte pas) : une fois epuise,
//!    seul un appel dont le jeton peut encore aboutir est traite (une lecture
//!    par index, avant la CSR), les autres recoivent 429 ; l'epuisement est
//!    journalise en `warn` une fois par minute au plus (nombre d'echecs
//!    seulement) ;
//! 3. le reste dans `agents::enroll::enroll` : signataire des ordres present
//!    (sinon 503 `enroll_unavailable` avant toute lecture de la CSR ou du
//!    jeton, la meme reponse pour tout jeton ; aussi quand le budget est
//!    epuise), CSR (400 `invalid_csr`), jeton
//!    qui peut aboutir (lecture par index, sinon 403 `enroll_refused`, la
//!    meme reponse pour un jeton inconnu, expire, lie a une autre cle ou
//!    inutilisable), lien agent joignable (503 `enroll_unavailable`, jamais
//!    pour un jeton refuse ; une ligne `error` par minute au plus, avec le
//!    nombre de refus), jeton consomme ou relu sous verrou (403), puis 202
//!    (demande deposee au signataire root, reessayer dans 2 s) ou 200
//!    (certificat).
//!
//! Ni le jeton, ni la CSR, ni le certificat ne sont journalises.
//!
//! Ecoute reduite ([`serve_panel_port`]) : l'acces direct (8443) se ferme
//! des qu'un domaine du panneau est confirme ; l'agent, lui, vise toujours
//! `https://<IPv4>:8443` avec l'epingle de `tls/panel.crt`. Le port sert
//! donc, une seule ecoute a la fois, avec les memes plafonds de connexions :
//! - le panneau complet tant que l'acces direct est ouvert ;
//! - sinon, tant qu'un jeton peut encore aboutir
//!   (`agents::enroll::listener_needed`), le seul [`listener_router`] :
//!   `POST /v1/agents/enroll`, 404 pour tout le reste, sans redirection ;
//! - sinon rien.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use api_types::servers::{EnrollAccepted, EnrollRequest, EnrolledAgent};
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use axum_server::Handle;
use axum_server::tls_rustls::RustlsConfig;
use shared::error::ApiError;
use tokio::sync::watch;

use super::client_ip::ClientIp;
use super::listener::{self, ConnLimits, Hardening};
use super::mfa::rate_limited;
use super::public_limit::Exhausted;
use crate::agents::enroll::{self, EnrollError, Enrolled, MAX_ENROLL_BODY};
use crate::auth::internal;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        // Chemin litteral : lu par le test de la matrice d'autorisation.
        .route("/v1/agents/enroll", post(enroll_agent))
        .layer(DefaultBodyLimit::max(MAX_ENROLL_BODY))
}

/// Refus unique : jeton inconnu, expire, lie a une autre cle, serveur deja
/// enregistre ou enrolement en echec. Toujours les memes octets.
fn refused() -> Response {
    ApiError::new(403, "enroll_refused", "Jeton de jonction refusé.").into_response()
}

/// `POST /v1/agents/enroll`
async fn enroll_agent(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    request: Request,
) -> Response {
    // Limite par adresse d'abord : une rafale d'une adresse ne fait lire ni
    // le corps, ni la CSR, ni la base. Refus par requete en debug : une
    // rafale ne remplit pas les journaux.
    if let Err(retry_after) = state.public_limits.enroll_ip(ip) {
        tracing::debug!(%ip, "enrolement refuse : trop d'appels");
        return rate_limited(retry_after);
    }
    let limits = &state.public_limits;
    let budget = limits.enroll_budget();
    if let Err(exhausted) = budget
        && let Some(failures) = exhausted.warn
    {
        tracing::warn!(
            "enrolement : {failures} echecs dans la minute (budget de l'instance epuise) ; \
             seuls les jetons de jonction valides sont traites"
        );
    }
    let body: Result<Json<EnrollRequest>, JsonRejection> =
        Json::from_request(request, &state).await;
    let input = match body {
        Ok(Json(input)) => input,
        Err(_) if budget.is_err() => return budget_refused(budget),
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            limits.enroll_failed();
            return ApiError::new(413, "payload_too_large", "Corps de la requête trop long.")
                .into_response();
        }
        Err(_) => {
            limits.enroll_failed();
            return ApiError::new(400, "invalid_body", "Corps attendu : { token, csr_pem }.")
                .into_response();
        }
    };
    // Budget epuise : seul un jeton qui peut encore aboutir passe, avant
    // toute verification de CSR (lecture par l'index du hache). Sans
    // signataire des ordres, aucun jeton n'est lu : `enroll` repond 503 a
    // tous, sans rien dire du jeton.
    if budget.is_err() && state.ops_signer.is_some() {
        match enroll::token_may_enroll(&state.db, &input.token).await {
            Ok(true) => {}
            Ok(false) => return budget_refused(budget),
            Err(e) => return internal("enrolement d'un agent", e).into_response(),
        }
    }
    let outcome = enroll::enroll(&state, &input.token, &input.csr_pem, ip).await;
    if matches!(outcome, Err(EnrollError::Refused | EnrollError::InvalidCsr)) {
        limits.enroll_failed();
    }
    // 503 : panne de l'instance, hors du budget d'echecs (revue P10) ; une
    // ligne `error` par minute au plus.
    let unavailable_log = match &outcome {
        Err(EnrollError::Unavailable(_)) => limits.enroll_unavailable(),
        _ => None,
    };
    match outcome {
        Ok(Enrolled::Issued(cert)) => {
            tracing::info!(%ip, server_id = %cert.server_id, "enrolement : certificat rendu");
            let mut res = Json(EnrolledAgent {
                server_id: cert.server_id.to_string(),
                cert_pem: cert.cert_pem,
                ca_pem: cert.ca_pem,
                link_addr: cert.link_addr.to_string(),
                link_server_name: cert.link_server_name,
                ops_public_key: Some(cert.ops_public_key),
            })
            .into_response();
            res.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            res
        }
        Ok(Enrolled::Pending) => {
            let mut res = (
                StatusCode::ACCEPTED,
                Json(EnrollAccepted {
                    retry_after_secs: enroll::ENROLL_RETRY_AFTER_SECS,
                }),
            )
                .into_response();
            res.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from(enroll::ENROLL_RETRY_AFTER_SECS),
            );
            res
        }
        Err(EnrollError::Refused) => {
            // Jeton inconnu compris : debug, une rafale ne remplit pas les journaux.
            tracing::debug!(%ip, "enrolement refuse");
            refused()
        }
        Err(EnrollError::InvalidCsr) => ApiError::new(
            400,
            "invalid_csr",
            "Demande de signature (CSR) invalide : une seule CSR PEM, clé ECDSA P-256.",
        )
        .into_response(),
        Err(EnrollError::Unavailable(why)) => {
            if let Some(refusals) = unavailable_log {
                tracing::error!(
                    "enrolement impossible : {why} ({refusals} refus depuis le dernier signalement)"
                );
            } else {
                tracing::debug!("enrolement impossible : {why}");
            }
            ApiError::new(
                503,
                "enroll_unavailable",
                "L'ajout de serveurs est momentanément indisponible sur cette instance.",
            )
            .into_response()
        }
        Err(EnrollError::Internal(e)) => internal("enrolement d'un agent", e).into_response(),
    }
}

/// 429 du budget d'echecs de l'instance epuise (refus par requete en debug).
fn budget_refused(budget: Result<(), Exhausted>) -> Response {
    tracing::debug!("enrolement refuse : budget d'echecs de l'instance epuise");
    rate_limited(budget.err().map_or(1, |e| e.retry_after))
}

async fn not_found() -> Response {
    ApiError::new(404, "not_found", "Ressource introuvable").into_response()
}

/// Routeur de l'ecoute reduite : la route d'enrolement seule, 404 pour tout
/// le reste (aucune page, aucune redirection) ; lecture du corps bornee
/// comme sur l'acces direct.
pub fn listener_router(state: AppState) -> Router {
    // Autre methode sur la route : 404 aussi (rien d'autre n'existe ici).
    let router = Router::new()
        .route("/v1/agents/enroll", post(enroll_agent).fallback(not_found))
        .layer(DefaultBodyLimit::max(MAX_ENROLL_BODY))
        .fallback(not_found)
        .with_state(state);
    listener::with_body_deadline(router, Hardening::PUBLIC.body_read)
}

/// Ce que sert le port de l'acces direct.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Closed,
    Direct,
    Enroll,
}

fn mode(direct: bool, enroll: bool) -> Mode {
    match (direct, enroll) {
        (true, _) => Mode::Direct,
        (false, true) => Mode::Enroll,
        (false, false) => Mode::Closed,
    }
}

/// Attend l'arret (ou la disparition de son emetteur), sans garder de
/// reference sur la valeur : le futur de [`serve_panel_port`] reste `Send`.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

/// Delai laisse aux requetes en cours quand l'ecoute change ou s'arrete.
const GRACE: Duration = Duration::from_secs(10);

/// Port de l'acces direct (voir le module) : `direct` (panneau complet)
/// tant que `direct_open` est vrai ; sinon `enroll` (ecoute reduite) tant
/// que `enroll_open` est vrai ; sinon ferme. Une seule ecoute a la fois :
/// la precedente est arretee (fermeture ordonnee, au plus [`GRACE`]) avant
/// l'ouverture de la suivante. Plafonds de connexions communs a toutes les
/// ouvertures successives ([`Hardening::PUBLIC`]). Jusqu'a `stop`.
pub async fn serve_panel_port(
    addr: SocketAddr,
    tls: RustlsConfig,
    direct: Router,
    enroll: Router,
    mut direct_open: watch::Receiver<bool>,
    mut enroll_open: watch::Receiver<bool>,
    mut stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let limits = ConnLimits::new(
        Hardening::PUBLIC.max_connections,
        Hardening::PUBLIC.max_per_ip,
    );
    // Emetteur de l'ouverture d'enrolement disparu : ecoute reduite fermee.
    let mut enroll_alive = true;
    let current = |direct: &watch::Receiver<bool>, enroll: &watch::Receiver<bool>, alive| {
        mode(*direct.borrow(), alive && *enroll.borrow())
    };
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        direct_open.borrow_and_update();
        enroll_open.borrow_and_update();
        let now = current(&direct_open, &enroll_open, enroll_alive);
        let router = match now {
            Mode::Direct => direct.clone(),
            Mode::Enroll => enroll.clone(),
            Mode::Closed => {
                tracing::info!(
                    "acces direct {addr} ferme : panneau servi par son domaine, aucun ajout de serveur en cours"
                );
                tokio::select! {
                    changed = direct_open.changed() => {
                        if changed.is_err() {
                            return Ok(());
                        }
                    }
                    changed = enroll_open.changed(), if enroll_alive => {
                        if changed.is_err() {
                            enroll_alive = false;
                        }
                    }
                    () = stopped(&mut stop) => return Ok(()),
                }
                continue;
            }
        };
        if now == Mode::Enroll {
            tracing::info!("ecoute d'enrolement {addr} ouverte (ajout de serveur en cours)");
        }
        let handle: Handle<SocketAddr> = Handle::new();
        let server = listener::tls(addr, tls.clone(), Hardening::PUBLIC, limits.clone())
            .handle(handle.clone())
            // Adresse du pair TCP : IP cliente (limitation de debit, audit).
            .serve(
                listener::with_idle_tracking(router)
                    .into_make_service_with_connect_info::<SocketAddr>(),
            );
        tokio::pin!(server);
        loop {
            tokio::select! {
                served = &mut server => return served,
                () = stopped(&mut stop) => {
                    handle.graceful_shutdown(Some(GRACE));
                    return (&mut server).await;
                }
                changed = direct_open.changed() => {
                    if changed.is_err() {
                        handle.graceful_shutdown(Some(GRACE));
                        return (&mut server).await;
                    }
                }
                changed = enroll_open.changed(), if enroll_alive => {
                    if changed.is_err() {
                        enroll_alive = false;
                    }
                }
            }
            if current(&direct_open, &enroll_open, enroll_alive) != now {
                handle.graceful_shutdown(Some(GRACE));
                (&mut server).await?;
                if now == Mode::Enroll {
                    tracing::info!("ecoute d'enrolement {addr} fermee");
                }
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_access_wins_then_enroll_then_closed() {
        assert_eq!(mode(true, true), Mode::Direct);
        assert_eq!(mode(true, false), Mode::Direct);
        assert_eq!(mode(false, true), Mode::Enroll);
        assert_eq!(mode(false, false), Mode::Closed);
    }
}
