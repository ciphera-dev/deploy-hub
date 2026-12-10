//! Jetons de jonction des serveurs distants (ADR 0004).
//!
//! Le proprietaire cree un jeton `cj_` + 32 octets du generateur du systeme
//! (base64 URL), valable [`JOIN_TOKEN_TTL`], a usage unique. La base n'en
//! garde que le SHA-256 (`session::hash_token`) ; le jeton n'apparait dans
//! aucun journal, aucune ligne d'audit, aucune erreur. L'identifiant du
//! futur serveur (`server_id`) est tire a la creation.
//!
//! Le jeton voyage dans une chaine de jonction opaque, `cj1_` +
//! base64url(`url\npin\ntoken`) :
//! - `url` : acces direct du panneau, `https://<IPv4 publique>:<port de
//!   l'acces direct>` (`Config::panel_port`, 8443 par defaut ; le domaine du
//!   panneau, servi par le proxy avec un certificat ACME, ne convient pas a
//!   l'epinglage). L'URL reste la meme quand l'acces direct est ferme par la
//!   confirmation d'un domaine du panneau : la tache 7 y ouvre alors une
//!   ecoute reduite a la route d'enrolement tant qu'un jeton est utilisable
//!   ([`has_usable_tokens`]) ;
//! - `pin` : SHA-256 (hexadecimal minuscule) de la cle publique (SPKI DER)
//!   de `tls/panel.crt`, stable au renouvellement du certificat ;
//! - `token` : le jeton.
//!
//! IP annoncee et lien agent ([`check_link`]) : l'agent distant visera l'IP
//! publique de l'instance (`Config::public_ip`), sur le port de l'acces
//! direct pour l'enrolement puis sur le port du lien. L'acces direct
//! n'ecoute qu'en IPv4 (`0.0.0.0`) : l'IP annoncee doit donc etre une IPv4
//! publiable (ni boucle locale, ni non specifiee, ni diffusion, ni
//! multicast, ni lien-local), et le lien doit couvrir l'IPv4 : `0.0.0.0`,
//! une IPv4 precise (derriere un NAT, l'IP privee est acceptee), ou `::`.
//! Pour `::`, la double pile est supposee : sous Linux, une socket sur `::`
//! recoit aussi l'IPv4 (`net.ipv6.bindv6only = 0`, le defaut) ; un hote regle
//! en IPv6 seule (`bindv6only = 1`) ne serait pas joignable, ce que le
//! panneau ne peut pas savoir d'ici (a ecrire dans le guide d'exploitation
//! des serveurs, tache 17 du plan). Une IPv6 precise est refusee.
//! `Config::public_ip6` n'est pas utilisee tant que le panneau n'ecoute pas
//! en IPv6.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::TryRng;
use rand::rngs::SysRng;
use serde_json::json;
use sha2::{Digest, Sha256};
use shared::config::Config;
use shared::ids::ServerId;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::agents::certs::PANEL_CRT;
use crate::agents::transport::{LINK_CRT, TrustedCas};
use crate::agents::{servers, signer};
use crate::auth::session::hash_token;
use crate::state::AppState;

// Chaine de jonction, durees de vie du jeton : `shared::join`, commun avec
// l'agent (`ciphera-agent join`), qui lit la chaine et borne son attente
// avec les memes valeurs.
use shared::join::TOKEN_BYTES;
pub use shared::join::{
    ENROLL_GRACE, JOIN_STRING_PREFIX, JOIN_TOKEN_PREFIX, JOIN_TOKEN_TTL, MAX_JOIN_STRING_LEN,
    join_string, parse_join_string,
};
#[cfg(test)]
use shared::join::{TOKEN_B64_LEN, valid_panel_url, valid_token};

/// Jetons non utilises et non expires au plus.
pub const MAX_PENDING_JOIN_TOKENS: i64 = 10;
/// Un jeton expire depuis plus longtemps est supprime.
pub const PURGE_AFTER: Duration = Duration::from_secs(24 * 3600);
/// Longueur maximale d'un nom de serveur.
pub const MAX_SERVER_NAME_CHARS: usize = 64;
/// Nom reserve au serveur du plan de controle.
pub const RESERVED_SERVER_NAME: &str = "local";
/// Origine de l'installeur par defaut (`<origine>/install.sh`) ; une
/// origine de releases choisie par l'operateur (`CIPHERA_RELEASE_BASE_URL`)
/// la remplace si elle passe [`installer_origin_ok`].
pub const DEFAULT_INSTALLER_ORIGIN: &str = Config::DEFAULT_RELEASE_BASE_URL;

/// Nouveau jeton `cj_` + 32 octets aleatoires (43 caracteres base64 URL).
pub fn generate() -> Result<Zeroizing<String>, rand::rngs::SysError> {
    let mut bytes = Zeroizing::new([0u8; TOKEN_BYTES]);
    SysRng.try_fill_bytes(bytes.as_mut())?;
    Ok(Zeroizing::new(format!(
        "{JOIN_TOKEN_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(bytes.as_ref())
    )))
}

/// URL d'acces direct du panneau : `https://<ip>:<port>`.
pub fn panel_url(ip: Ipv4Addr, port: u16) -> String {
    format!("https://{}", SocketAddrV4::new(ip, port))
}

/// Epingle du panneau : SHA-256 (hexadecimal minuscule) de la cle publique
/// (SPKI DER) de `<config_dir>/tls/panel.crt`.
pub fn panel_pin(config_dir: &Path) -> io::Result<String> {
    let pem = std::fs::read_to_string(config_dir.join(PANEL_CRT))?;
    let spki = pki::der_from_pem(&pem)
        .and_then(|der| pki::public_key_der(&der))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "certificat du panneau illisible",
            )
        })?;
    Ok(Sha256::digest(&spki)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Origine d'installeur sure a placer dans une commande shell : exactement
/// `https://` + hote en `[a-z0-9.-]` (commencant par une lettre ou un
/// chiffre) + port decimal facultatif, sans chemin, sans `/` final ni aucun
/// autre caractere (ni espace, ni `;`, ni `$`, ni guillemet, ni crochet).
pub fn installer_origin_ok(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("https://") else {
        return false;
    };
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host.as_bytes()[0].is_ascii_alphanumeric()
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'));
    let port_ok = port.is_none_or(|p| {
        !p.is_empty()
            && p.len() <= 5
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|n| n != 0)
    });
    host_ok && port_ok
}

/// Commande a lancer sur le serveur a ajouter : HTTPS seulement, y compris
/// apres redirection (`--proto '=https'`), TLS 1.2 au moins. L'origine de
/// l'operateur n'est reprise que si [`installer_origin_ok`] ; sinon
/// l'origine par defaut. Ne contient pas la chaine de jonction :
/// l'installeur la demande sans echo (`--join-prompt`), elle est donnee a
/// part (jamais dans la liste des processus ni l'historique du shell).
pub fn install_command(release_base_url: &str) -> String {
    let origin = if installer_origin_ok(release_base_url) {
        release_base_url
    } else {
        DEFAULT_INSTALLER_ORIGIN
    };
    format!(
        "curl --proto '=https' --tlsv1.2 -fsSL {origin}/install.sh | sudo sh -s -- --join-prompt"
    )
}

/// Nom de serveur refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    /// Vide, trop long, hors de `[A-Za-z0-9._-]` ou ne commencant pas par
    /// une lettre ou un chiffre.
    Invalid,
    /// `local` (sans tenir compte de la casse).
    Reserved,
}

impl NameError {
    /// Explication pour l'operateur (panneau et `ciphera admin`).
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Invalid => {
                "Nom du serveur : 1 à 64 caractères parmi lettres, chiffres, « - », « _ » et « . »."
            }
            Self::Reserved => "Le nom « local » est réservé au serveur de cette instance.",
        }
    }
}

/// Nom de serveur : espaces de bord retires, 1 a 64 caracteres parmi les
/// lettres ASCII, chiffres, `-`, `_` et `.`, le premier etant une lettre ou
/// un chiffre (ni `.`, ni `..`, ni `-x` pris pour une option) ; `local`
/// reserve.
pub fn clean_server_name(raw: &str) -> Result<String, NameError> {
    let name = raw.trim();
    if name.is_empty()
        || name.len() > MAX_SERVER_NAME_CHARS
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(NameError::Invalid);
    }
    if name.eq_ignore_ascii_case(RESERVED_SERVER_NAME) {
        return Err(NameError::Reserved);
    }
    Ok(name.to_string())
}

/// Raison pour laquelle aucun agent distant ne pourrait joindre le lien.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRefusal {
    /// `CIPHERA_AGENT_LINK_BIND` est une boucle locale.
    Loopback,
    /// Aucune IP publique utilisable (`Config::public_ip` absente, de boucle
    /// locale, non specifiee, de diffusion, multicast ou lien-local).
    PublicIpUnknown,
    /// IP publique IPv6 : l'acces direct du panneau n'ecoute qu'en IPv4.
    PublicIpNotIpv4,
    /// Le lien n'ecoute pas en IPv4 (IPv6 precise).
    FamilyMismatch,
}

impl LinkRefusal {
    /// Code d'erreur de l'API (409).
    pub fn code(self) -> &'static str {
        match self {
            Self::Loopback => "link_not_reachable",
            Self::PublicIpUnknown => "public_ip_unknown",
            Self::PublicIpNotIpv4 => "public_ip_not_ipv4",
            Self::FamilyMismatch => "link_family_mismatch",
        }
    }

    /// Explication et correction (panneau et `ciphera admin`).
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Loopback => {
                "Le lien des agents n'écoute que cette machine : un serveur distant ne pourrait pas \
                 s'y connecter. Ouvrez-le avec CIPHERA_AGENT_LINK_BIND (par exemple 0.0.0.0), \
                 autorisez le port UDP du lien dans le pare-feu, puis redémarrez Ciphera."
            }
            Self::PublicIpUnknown => {
                "L'IP publique de cette instance est inconnue ou inutilisable (boucle locale, \
                 adresse lien-local…) : définissez CIPHERA_PUBLIC_IP avec l'IPv4 publique du \
                 serveur, puis redémarrez Ciphera."
            }
            Self::PublicIpNotIpv4 => {
                "L'IP publique de cette instance est une IPv6, mais l'accès direct du panneau \
                 n'écoute qu'en IPv4 : définissez CIPHERA_PUBLIC_IP avec l'IPv4 publique du \
                 serveur, puis redémarrez Ciphera."
            }
            Self::FamilyMismatch => {
                "Le lien des agents n'écoute pas en IPv4 : posez CIPHERA_AGENT_LINK_BIND à \
                 0.0.0.0, à l'IPv4 du serveur ou à ::, puis redémarrez Ciphera."
            }
        }
    }
}

/// IPv4 publique annoncee aux agents distants (voir l'en-tete du module).
pub fn check_link(cfg: &Config) -> Result<Ipv4Addr, LinkRefusal> {
    if !cfg.agent_link_is_public() {
        return Err(LinkRefusal::Loopback);
    }
    let ip = cfg.public_ip.ok_or(LinkRefusal::PublicIpUnknown)?;
    let unusable = match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_link_local()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.segments()[0] & 0xffc0 == 0xfe80
                || v6.to_ipv4_mapped().is_some()
        }
    };
    if unusable {
        return Err(LinkRefusal::PublicIpUnknown);
    }
    let IpAddr::V4(v4) = ip else {
        return Err(LinkRefusal::PublicIpNotIpv4);
    };
    match cfg.agent_link_bind {
        IpAddr::V4(_) => Ok(v4),
        IpAddr::V6(v6) if v6.is_unspecified() => Ok(v4),
        IpAddr::V6(_) => Err(LinkRefusal::FamilyMismatch),
    }
}

/// Verrou des creations de jetons (compte des jetons en attente et unicite
/// des noms), jusqu'a la fin de la transaction.
pub async fn lock(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('ciphera.join_tokens'))")
        .execute(conn)
        .await?;
    Ok(())
}

/// Supprime les jetons expires depuis plus de [`PURGE_AFTER`] et vide le
/// certificat des jetons expires depuis plus de [`ENROLL_GRACE`] (il n'est
/// plus rendu ; pendant le delai de grace, l'agent qui a utilise le jeton
/// dans les dernieres minutes peut encore le relever).
pub async fn purge(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM join_tokens WHERE expires_at < now() - make_interval(secs => $1)")
        .bind(PURGE_AFTER.as_secs_f64())
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "UPDATE join_tokens SET cert_pem = NULL \
         WHERE cert_pem IS NOT NULL AND expires_at <= now() - make_interval(secs => $1)",
    )
    .bind(ENROLL_GRACE.as_secs_f64())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Jeton qui peut encore aboutir : non emis, et non expire, ou deja utilise
/// et dans le delai de grace (`$GRACE` : secondes de [`ENROLL_GRACE`]).
const USABLE: &str = "issued_at IS NULL \
     AND (expires_at > now() \
          OR (used_at IS NOT NULL AND expires_at > now() - make_interval(secs => $GRACE)))";

fn usable(grace_param: &str) -> String {
    USABLE.replace("$GRACE", grace_param)
}

/// Vrai s'il existe un jeton qui peut encore aboutir (voir [`USABLE`]) :
/// la tache 7 n'ouvre l'ecoute d'enrolement, quand l'acces direct est
/// ferme, que dans ce cas.
pub async fn has_usable_tokens(db: &PgPool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM join_tokens WHERE {})",
        usable("$1")
    )))
    .bind(ENROLL_GRACE.as_secs_f64())
    .fetch_one(db)
    .await
}

/// Jetons non utilises et non expires.
pub async fn pending_count(conn: &mut PgConnection) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM join_tokens WHERE used_at IS NULL AND expires_at > now()",
    )
    .fetch_one(conn)
    .await
}

/// Vrai si `name` (sans tenir compte de la casse) est celui d'un serveur
/// distant non revoque, ou d'un jeton qui peut encore aboutir : non utilise
/// et non expire, ou utilise sans certificat dans le delai de grace.
pub async fn name_taken(conn: &mut PgConnection, name: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM servers \
                        WHERE kind = 'remote' AND revoked_at IS NULL AND lower(name) = lower($1)) \
             OR EXISTS (SELECT 1 FROM join_tokens \
                        WHERE lower(server_name) = lower($1) AND {})",
        usable("$2")
    )))
    .bind(name)
    .bind(ENROLL_GRACE.as_secs_f64())
    .fetch_one(conn)
    .await
}

/// Creation de jeton refusee par les controles en base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateRefusal {
    /// Nom pris par un serveur distant actif ou un jeton encore utilisable.
    NameTaken,
    /// [`MAX_PENDING_JOIN_TOKENS`] jetons en attente.
    TooManyPending,
}

impl CreateRefusal {
    /// Code d'erreur de l'API (409).
    pub fn code(self) -> &'static str {
        match self {
            Self::NameTaken => "name_taken",
            Self::TooManyPending => "too_many_pending",
        }
    }

    /// Explication pour l'operateur (panneau et `ciphera admin`).
    pub fn explanation(self) -> &'static str {
        match self {
            Self::NameTaken => "Ce nom est déjà pris par un serveur ou un ajout en cours.",
            Self::TooManyPending => {
                "10 ajouts de serveur en attente au plus : attendez qu'un jeton soit utilisé ou expire."
            }
        }
    }
}

/// Controles en base d'une creation de jeton (route et `ciphera admin
/// create-join-token`) : nom libre, nombre de jetons en attente. A refaire
/// sous [`lock`] dans la transaction de l'insertion.
pub async fn creation_refusal(
    conn: &mut PgConnection,
    name: &str,
) -> sqlx::Result<Option<CreateRefusal>> {
    if name_taken(&mut *conn, name).await? {
        return Ok(Some(CreateRefusal::NameTaken));
    }
    if pending_count(&mut *conn).await? >= MAX_PENDING_JOIN_TOKENS {
        return Ok(Some(CreateRefusal::TooManyPending));
    }
    Ok(None)
}

const TS: &str = "'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'";

/// Jeton cree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inserted {
    pub id: Uuid,
    pub server_id: ServerId,
    /// RFC 3339 (UTC).
    pub expires_at: String,
}

/// Enregistre le hache de `token` pour le serveur `name` (nouvel
/// identifiant de serveur), valable [`JOIN_TOKEN_TTL`]. `created_by` :
/// compte du proprietaire, `None` pour `ciphera admin` (root).
pub async fn insert(
    conn: &mut PgConnection,
    name: &str,
    token: &str,
    created_by: Option<Uuid>,
) -> sqlx::Result<Inserted> {
    let id = Uuid::new_v4();
    let server_id = ServerId::new();
    let expires_at: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "INSERT INTO join_tokens (id, token_hash, server_name, created_by, expires_at, server_id) \
         VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5), $6) \
         RETURNING to_char(expires_at AT TIME ZONE 'UTC', {TS})"
    )))
    .bind(id)
    .bind(hash_token(token))
    .bind(name)
    .bind(created_by)
    .bind(JOIN_TOKEN_TTL.as_secs_f64())
    .bind(server_id.0)
    .fetch_one(conn)
    .await?;
    Ok(Inserted {
        id,
        server_id,
        expires_at,
    })
}

/// Audit d'une creation de jeton : `action` (`server.join_token.create`
/// pour la route, `server.join_token.create.cli` pour `ciphera admin`),
/// acteur (aucun en ligne de commande), nom, identifiants et echeance ;
/// jamais le jeton.
pub async fn audit_creation(
    conn: &mut PgConnection,
    actor: Option<Uuid>,
    action: &str,
    name: &str,
    created: &Inserted,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, $3, 'join_token', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(json!({
        "server_name": name,
        "token_id": created.id,
        "server_id": created.server_id.0,
        "expires_at": created.expires_at,
    }))
    .execute(conn)
    .await?;
    Ok(())
}

/// Etat d'un jeton (voir `api_types::servers::JoinTokenState`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// `pending`, `connecting`, `ready` ou `expired`.
    pub state: String,
    pub server_id: Uuid,
    /// RFC 3339 (UTC).
    pub expires_at: String,
}

/// Etat du jeton `id` ; `None` s'il n'existe pas (ou a ete purge).
pub async fn status(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<Status>> {
    let row: Option<(String, Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT CASE \
                  WHEN EXISTS (SELECT 1 FROM servers s WHERE s.id = t.server_id) THEN 'ready' \
                  WHEN t.used_at IS NULL AND t.expires_at > now() THEN 'pending' \
                  WHEN t.used_at IS NOT NULL \
                       AND t.expires_at > now() - make_interval(secs => $2) THEN 'connecting' \
                  ELSE 'expired' END, \
                t.server_id, \
                to_char(t.expires_at AT TIME ZONE 'UTC', {TS}) \
         FROM join_tokens t WHERE t.id = $1"
    )))
    .bind(id)
    .bind(ENROLL_GRACE.as_secs_f64())
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(state, server_id, expires_at)| Status {
        state,
        server_id,
        expires_at,
    }))
}

// --- Enrolement (tache 7) ---------------------------------------------------

/// Corps maximal de `POST /v1/agents/enroll` (jeton et CSR d'au plus
/// [`pki::MAX_CSR_PEM_BYTES`], echappee en JSON).
pub const MAX_ENROLL_BODY: usize = 8 * 1024;
/// Delai conseille a l'agent avant de sonder a nouveau (reponse 202).
pub const ENROLL_RETRY_AFTER_SECS: u32 = 2;
/// Une demande au signataire restee sans issue (le signataire supprime
/// toute demande et ne signale un refus que dans son journal) est
/// redeposee, avec un nouvel identifiant, apres ce delai, puis apres un
/// delai double a chaque fois, jusqu'a [`REDEPOSIT_MAX`].
pub const REDEPOSIT_AFTER: Duration = Duration::from_secs(10);
/// Plus long delai entre deux depots pour un meme serveur.
pub const REDEPOSIT_MAX: Duration = Duration::from_secs(300);
/// Nom du lien agent annonce (SAN DNS exige de `tls/link.crt`).
pub const LINK_SERVER_NAME: &str = "localhost";
/// Jetons emis releves au plus par passage.
const COLLECT_BATCH: i64 = 64;
/// Purge des jetons expires : un passage de [`run`] sur ce nombre.
const PURGE_EVERY: u32 = 30;

/// Dernier depot d'une demande d'enrolement, par serveur (en memoire : un
/// redemarrage du service fait seulement redeposer plus tot).
#[derive(Clone, Copy, Debug)]
struct Deposit {
    at: std::time::Instant,
    wait: Duration,
}

/// Depots en cours, partages par l'application.
#[derive(Clone, Default)]
pub struct Deposits(std::sync::Arc<std::sync::Mutex<std::collections::HashMap<ServerId, Deposit>>>);

impl std::fmt::Debug for Deposits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deposits").finish_non_exhaustive()
    }
}

impl Deposits {
    fn map(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<ServerId, Deposit>> {
        // Aucune operation ne panique sous ce verrou.
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Vrai (et le depot note) si une demande doit etre deposee pour
    /// `server` : aucune encore, ou la precedente sans issue depuis son
    /// delai d'attente.
    fn due(&self, server: ServerId) -> bool {
        let now = std::time::Instant::now();
        let mut map = self.map();
        // Jetons d'au plus 70 min : les depots plus anciens sont oublies.
        map.retain(|_, d| now.duration_since(d.at) < JOIN_TOKEN_TTL + ENROLL_GRACE);
        match map.get_mut(&server) {
            Some(d) if now.duration_since(d.at) < d.wait => false,
            Some(d) => {
                d.at = now;
                d.wait = (d.wait * 2).min(REDEPOSIT_MAX);
                true
            }
            None => {
                map.insert(
                    server,
                    Deposit {
                        at: now,
                        wait: REDEPOSIT_AFTER,
                    },
                );
                true
            }
        }
    }

    /// Le depot de `server` n'a pas abouti (ecriture impossible) : a refaire
    /// au prochain sondage.
    fn failed(&self, server: ServerId) {
        self.map().remove(&server);
    }

    /// Oublie le depot de `server` (serveur enregistre ; tests).
    pub fn forget(&self, server: ServerId) {
        self.map().remove(&server);
    }

    /// Vieillit le depot de `server` de `by` (tests du redepot).
    pub fn age(&self, server: ServerId, by: Duration) {
        if let Some(d) = self.map().get_mut(&server)
            && let Some(at) = d.at.checked_sub(by)
        {
            d.at = at;
        }
    }
}

/// Certificat rendu a l'agent.
#[derive(Debug, Clone)]
pub struct Certificate {
    pub server_id: ServerId,
    pub cert_pem: String,
    /// `ca/ca.crt`, puis `ca/ca-next.crt` pendant une rotation.
    pub ca_pem: String,
    /// IPv4 publique de l'instance et port du lien.
    pub link_addr: SocketAddrV4,
    pub link_server_name: String,
    /// Cle publique des ordres signes (`ed25519 <base64>`), ecrite en root
    /// par `ciphera-agent join` : toujours rendue (sans signataire, aucun
    /// certificat n'est servi, voir [`enroll`]).
    pub ops_public_key: String,
}

/// Issue d'un appel d'enrolement.
#[derive(Debug)]
pub enum Enrolled {
    Issued(Certificate),
    /// Demande deposee (ou en attente) au signataire root.
    Pending,
}

/// Refus d'un appel d'enrolement.
#[derive(Debug)]
pub enum EnrollError {
    /// CSR refusee par [`pki::csr_public_key`] (jeton non examine).
    InvalidCsr,
    /// Jeton inconnu, expire, lie a une autre cle, serveur deja enregistre
    /// ou revoque, cle deja certifiee, enrolement en echec : une seule
    /// reponse, sans detail.
    Refused,
    /// Signataire des ordres absent (cle illisible au demarrage), lien agent
    /// injoignable, ou certificat du lien sans `localhost`.
    Unavailable(String),
    Internal(String),
}

impl From<sqlx::Error> for EnrollError {
    fn from(e: sqlx::Error) -> Self {
        Self::Internal(format!("base de donnees : {e}"))
    }
}

/// Nom du lien annonce a l'agent : [`LINK_SERVER_NAME`], s'il figure dans
/// les SAN de `tls/link.crt`.
async fn link_server_name(config_dir: &Path) -> Result<String, EnrollError> {
    let pem = tokio::fs::read_to_string(config_dir.join(LINK_CRT))
        .await
        .map_err(|e| EnrollError::Unavailable(format!("{LINK_CRT} illisible : {e}")))?;
    let found = pki::server_identity(&pem)
        .and_then(|id| {
            id.split_once(' ')
                .map(|(_, sans)| sans.split(',').any(|s| s == LINK_SERVER_NAME))
        })
        .unwrap_or(false);
    if !found {
        return Err(EnrollError::Unavailable(format!(
            "{LINK_CRT} sans le nom {LINK_SERVER_NAME}"
        )));
    }
    Ok(LINK_SERVER_NAME.to_string())
}

/// Certificat d'enrolement verifie avant d'etre servi ou enregistre : emis
/// par une CA de confiance, identifiant `server`, cle d'empreinte `key`.
/// Rend l'empreinte du certificat.
fn verify_issued(cas: &TrustedCas, pem: &str, server: ServerId, key: &str) -> Option<String> {
    let der = pki::der_from_pem(pem)?;
    cas.issuer_of(&der)?;
    if pki::agent_id_from_cert(&der) != Some(server) {
        return None;
    }
    let spki = pki::public_key_der(&der)?;
    (pki::fingerprint_sha256(&spki) == key).then(|| pki::fingerprint_sha256(&der))
}

/// Ligne du jeton apres consommation (ou relecture par la meme cle).
#[derive(sqlx::FromRow)]
struct Claimed {
    id: Uuid,
    server_id: ServerId,
    server_name: String,
    first_use: bool,
    issued: bool,
    cert_pem: Option<String>,
}

/// Condition d'un jeton qui peut encore etre consomme ou relu : non utilise
/// et non expire ; ou deja utilise par la cle `$2` (toute cle si `$2` est
/// NULL) et dans `expires_at + ENROLL_GRACE` (`$3`).
const CLAIMABLE: &str = "t.token_hash = $1 \
     AND ((t.used_at IS NULL AND t.expires_at > now()) \
          OR (t.used_at IS NOT NULL AND ($2::text IS NULL OR t.spki_sha256 = $2) \
              AND t.expires_at > now() - make_interval(secs => $3)))";

/// Vrai si `hash` est celui d'un jeton qui peut encore aboutir pour la cle
/// `key` (`None` : quelle que soit la cle). Lecture seule, par l'index unique
/// de `token_hash`, sans verrou : sert de controle bon marche avant tout
/// travail couteux (lecture de fichiers, verrou de la ligne, budget d'echecs
/// de l'instance). Le `claim` reste seul juge.
async fn claimable(db: &PgPool, hash: &[u8], key: Option<&str>) -> sqlx::Result<bool> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS (SELECT 1 FROM join_tokens t WHERE {CLAIMABLE})"
    )))
    .bind(hash)
    .bind(key)
    .bind(ENROLL_GRACE.as_secs_f64())
    .fetch_one(db)
    .await
}

/// Vrai si `token` peut encore aboutir (quelle que soit la cle) : seul un
/// tel jeton passe quand le budget d'echecs de l'instance est epuise
/// (`http::enroll`).
pub async fn token_may_enroll(db: &PgPool, token: &str) -> sqlx::Result<bool> {
    claimable(db, &hash_token(token), None).await
}

/// Consomme le jeton de hache `hash` pour la cle `key`, ou le relit s'il
/// est deja lie a cette cle : une seule instruction, qui pose le verrou de
/// la ligne jusqu'a la fin de la transaction ([`CLAIMABLE`]). Rien d'autre
/// (jeton inconnu, expire, lie a une autre cle : aucune ligne, meme
/// travail).
async fn claim(conn: &mut PgConnection, hash: &[u8], key: &str) -> sqlx::Result<Option<Claimed>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE join_tokens t SET used_at = COALESCE(t.used_at, now()), spki_sha256 = $2 \
         WHERE {CLAIMABLE} \
         RETURNING t.id, t.server_id, t.server_name, t.used_at = now() AS first_use, \
                   t.issued_at IS NOT NULL AS issued, t.cert_pem"
    )))
    .bind(hash)
    .bind(key)
    .bind(ENROLL_GRACE.as_secs_f64())
    .fetch_optional(conn)
    .await
}

/// Etat autour d'un jeton verrouille : serveur deja enregistre, revoque,
/// cle deja certifiee par un autre jeton.
#[derive(sqlx::FromRow)]
struct Around {
    registered: bool,
    revoked: bool,
    key_reused: bool,
}

/// Relit [`Around`] **dans une instruction a part**, apres le verrou du
/// jeton. En READ COMMITTED, une instruction qui a attendu le verrou d'une
/// ligne relit cette ligne a jour, mais ses sous-requetes sur d'autres
/// tables gardent l'instantane pris a son debut : une ligne `servers` creee
/// pendant l'attente (releve ou sondage concurrent) y serait invisible.
/// Une nouvelle instruction prend un nouvel instantane et la voit.
async fn around(
    conn: &mut PgConnection,
    token: Uuid,
    server: ServerId,
    key: &str,
) -> sqlx::Result<Around> {
    sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM servers s WHERE s.id = $1) AS registered, \
                EXISTS (SELECT 1 FROM servers s \
                        WHERE s.id = $1 AND s.revoked_at IS NOT NULL) AS revoked, \
                EXISTS (SELECT 1 FROM join_tokens o \
                        WHERE o.spki_sha256 = $2 AND o.id <> $3 \
                          AND o.issued_at IS NOT NULL) AS key_reused",
    )
    .bind(server)
    .bind(key)
    .bind(token)
    .fetch_one(conn)
    .await
}

async fn audit(
    conn: &mut PgConnection,
    action: &str,
    detail: serde_json::Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, NULL, $2, 'server', $3)",
    )
    .bind(Uuid::new_v4())
    .bind(action)
    .bind(detail)
    .execute(conn)
    .await?;
    Ok(())
}

/// Enrolement d'un agent (`POST /v1/agents/enroll`) : voir
/// `http::enroll`. Le jeton est toujours hache (meme mal forme) ; un
/// refus lie au jeton est toujours [`EnrollError::Refused`]. Le jeton et la
/// CSR ne sont jamais journalises ni audites.
///
/// Sans signataire des ordres (`AppState::ops_signer`), refus
/// [`EnrollError::Unavailable`] avant tout le reste (suivi m1) : ni la CSR
/// ni le jeton ne sont lus, rien n'est consomme, et la reponse est la meme
/// pour tout jeton. Un noeud enrole sans la cle publique des ordres
/// refuserait toute action root.
///
/// Un jeton refuse ne coute qu'une verification de CSR et une lecture par
/// index ([`claimable`]), sans verrou, avant meme le controle du lien agent
/// (le 503 est reserve a un jeton qui peut aboutir) : les fichiers
/// (`tls/link.crt`, CA) ne sont lus qu'ensuite, de facon asynchrone et **avant** de prendre le
/// verrou du jeton, pour que la fenetre du verrou ne contienne que des
/// requetes SQL. Puis tout se passe dans la transaction du `claim`, sous ce
/// verrou : l'etat du serveur est relu apres le verrou ([`around`]), la
/// ligne `servers` d'un certificat emis y est creee avant qu'il soit servi
/// (jamais de 200 sans ligne `servers`), et une erreur avant la validation
/// annule la consommation du jeton.
///
/// `observed` : adresse du client (`ClientIp`). Si c'est une IPv4 publique
/// ([`servers::suggested_public_ip`]), elle devient l'IP publique proposee
/// du serveur (`servers.public_ipv4`, encore vide et jamais fixee par un
/// administrateur) quand le
/// certificat est servi, que la ligne `servers` vienne de ce sondage ou de
/// la releve.
pub async fn enroll(
    state: &AppState,
    token: &str,
    csr_pem: &str,
    observed: IpAddr,
) -> Result<Enrolled, EnrollError> {
    let Some(ops_signer) = state.ops_signer.as_ref() else {
        return Err(EnrollError::Unavailable(
            "cle de signature des ordres indisponible (voir le demarrage du service)".into(),
        ));
    };
    let hash = hash_token(token);
    let spki = pki::csr_public_key(csr_pem).map_err(|_| EnrollError::InvalidCsr)?;
    let key = pki::fingerprint_sha256(&spki);
    // Jeton d'abord : un jeton qui ne peut pas aboutir est refuse (et compte
    // dans le budget d'echecs) sans jamais apprendre l'etat du lien agent.
    if !claimable(&state.db, &hash, Some(&key)).await? {
        return Err(EnrollError::Refused);
    }
    let cfg = &state.cfg;
    let ip =
        check_link(cfg).map_err(|why| EnrollError::Unavailable(format!("lien agent : {why:?}")))?;
    let config_dir = cfg.config_dir.clone();
    let (link_server_name, cas) = tokio::join!(
        link_server_name(&cfg.config_dir),
        tokio::task::spawn_blocking(move || TrustedCas::load(&config_dir)),
    );
    let link_server_name = link_server_name?;
    let cas = cas
        .map_err(|e| EnrollError::Internal(format!("lecture des CA interrompue : {e}")))?
        .map_err(|e| EnrollError::Internal(format!("CA de l'instance illisibles : {e}")))?;

    let mut tx = state.db.begin().await?;
    let Some(claimed) = claim(&mut tx, &hash, &key).await? else {
        return Err(EnrollError::Refused);
    };
    let around = around(&mut tx, claimed.id, claimed.server_id, &key).await?;
    if claimed.first_use {
        audit(
            &mut tx,
            "server.join_token.use",
            json!({
                "token_id": claimed.id,
                "server_id": claimed.server_id.0,
                "public_key_sha256": key,
            }),
        )
        .await?;
    }
    if around.revoked {
        tx.commit().await?;
        return Err(EnrollError::Refused);
    }
    if claimed.issued {
        // Echec marque, ou certificat vide apres le delai de grace.
        let Some(cert_pem) = claimed.cert_pem else {
            tx.commit().await?;
            return Err(EnrollError::Refused);
        };
        let registration = if around.registered {
            Registration::Already
        } else {
            create_server(
                &mut tx,
                &cas,
                claimed.id,
                claimed.server_id,
                &claimed.server_name,
                &cert_pem,
                &key,
            )
            .await?
        };
        // Certificat servi seulement avec sa ligne `servers` (creee ici ou
        // deja la) et apres verification (CA, identifiant, cle) ; l'IP
        // observee n'est notee que pour un certificat servi.
        let served = registration != Registration::Failed
            && verify_issued(&cas, &cert_pem, claimed.server_id, &key).is_some();
        if served {
            suggest_public_ipv4(&mut tx, claimed.server_id, observed).await?;
        }
        tx.commit().await?;
        if !served {
            return Err(EnrollError::Refused);
        }
        state.enrollments.forget(claimed.server_id);
        return Ok(Enrolled::Issued(Certificate {
            server_id: claimed.server_id,
            cert_pem,
            ca_pem: cas.pem(),
            link_addr: SocketAddrV4::new(ip, cfg.agent_link_port),
            link_server_name,
            ops_public_key: ops_signer.public_key_text(),
        }));
    }
    tx.commit().await?;
    // Jamais de demande pour un serveur deja enregistre, ni pour une cle
    // deja certifiee par un autre jeton (refus definitifs du signataire).
    if around.registered || around.key_reused {
        return Err(EnrollError::Refused);
    }
    if state.enrollments.due(claimed.server_id) {
        let request = signer::CertRequest::enroll(claimed.server_id, claimed.id, csr_pem)
            .ok_or(EnrollError::InvalidCsr)?;
        if let Err(e) = signer::write_request(&cfg.data_dir, &request) {
            state.enrollments.failed(claimed.server_id);
            return Err(EnrollError::Internal(format!(
                "demande d'enrolement non deposee : {e}"
            )));
        }
        tracing::info!(server_id = %claimed.server_id, "enrolement : demande deposee au signataire");
    }
    Ok(Enrolled::Pending)
}

/// IP publique proposee a l'enrolement : `observed` si c'est une IPv4
/// unicast globale, ecrite seulement si le serveur n'en a pas encore (une
/// adresse deja connue n'est jamais remplacee par celle du lien, qui peut
/// etre celle d'un NAT), ni si un administrateur a deja fixe ses IP
/// (`public_ip_edited_at`, precision P02 : une IP effacee dans le panneau
/// n'est jamais remise par un sondage rejoue).
async fn suggest_public_ipv4(
    conn: &mut PgConnection,
    server: ServerId,
    observed: IpAddr,
) -> sqlx::Result<()> {
    let Some(IpAddr::V4(v4)) = servers::suggested_public_ip(observed) else {
        return Ok(());
    };
    sqlx::query(
        "UPDATE servers SET public_ipv4 = $2::inet \
         WHERE id = $1 AND public_ipv4 IS NULL AND public_ip_edited_at IS NULL",
    )
    .bind(server)
    .bind(v4.to_string())
    .execute(conn)
    .await?;
    Ok(())
}

/// Issue de l'enregistrement d'un serveur enrole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Registration {
    /// Ligne `servers` creee.
    Registered,
    /// Deja enregistre.
    Already,
    /// Echec marque (certificat retire du jeton) et audite.
    Failed,
    /// Rien a faire (certificat absent).
    Skipped,
}

/// Marque l'echec de l'enrolement du jeton `token` (certificat retire : il
/// n'est plus ni servi ni releve) et l'audite, dans `conn`.
async fn mark_failed(
    conn: &mut PgConnection,
    token: Uuid,
    server: ServerId,
    name: &str,
    reason: &str,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE join_tokens SET cert_pem = NULL WHERE id = $1")
        .bind(token)
        .execute(&mut *conn)
        .await?;
    audit(
        conn,
        "server.enroll.failure",
        json!({ "token_id": token, "server_id": server.0, "name": name, "reason": reason }),
    )
    .await
}

/// Cree, dans `conn` (ligne du jeton `token` deja verrouillee par
/// l'appelant), la ligne `servers` du certificat d'enrolement `cert_pem`
/// apres l'avoir verifie (CA, identifiant `server`, cle d'empreinte `key`),
/// et l'audite (`server.enroll`). Nom deja pris (`servers_active_remote_name`)
/// ou certificat refuse : echec marque et audite une fois, sans nouvel
/// essai. L'appelant valide la transaction.
async fn create_server(
    conn: &mut PgConnection,
    cas: &TrustedCas,
    token: Uuid,
    server: ServerId,
    name: &str,
    cert_pem: &str,
    key: &str,
) -> sqlx::Result<Registration> {
    let Some(fingerprint) = verify_issued(cas, cert_pem, server, key) else {
        tracing::error!(server_id = %server, "enrolement : certificat du signataire refuse (CA, identifiant ou cle)");
        mark_failed(conn, token, server, name, "certificate_rejected").await?;
        return Ok(Registration::Failed);
    };
    // Point de reprise : un nom deja pris n'annule pas la transaction, qui
    // marque alors l'echec.
    sqlx::query("SAVEPOINT enroll_insert")
        .execute(&mut *conn)
        .await?;
    let inserted = sqlx::query(
        "INSERT INTO servers (id, name, kind, role, cert_fingerprint) \
         VALUES ($1, $2, 'remote', 'node', $3)",
    )
    .bind(server)
    .bind(name)
    .bind(&fingerprint)
    .execute(&mut *conn)
    .await
    .map(|_| ());
    if inserted.is_err() {
        sqlx::query("ROLLBACK TO SAVEPOINT enroll_insert")
            .execute(&mut *conn)
            .await?;
    }
    match inserted {
        Ok(()) => {
            audit(
                conn,
                "server.enroll",
                json!({
                    "token_id": token,
                    "server_id": server.0,
                    "name": name,
                    "cert_fingerprint": fingerprint,
                }),
            )
            .await?;
            tracing::info!(server_id = %server, "serveur distant enregistre");
            Ok(Registration::Registered)
        }
        Err(e)
            if e.as_database_error().and_then(|d| d.constraint())
                == Some("servers_active_remote_name") =>
        {
            tracing::error!(server_id = %server, "enrolement : nom de serveur deja pris, enrolement abandonne");
            mark_failed(conn, token, server, name, "name_taken").await?;
            Ok(Registration::Failed)
        }
        Err(e) => Err(e),
    }
}

/// Jeton emis : serveur, nom, certificat, empreinte de la cle.
type IssuedRow = (ServerId, String, Option<String>, Option<String>);

/// Releve d'un jeton emis par le signataire (le signataire pose lui-meme
/// `issued_at` et `cert_pem`) : ligne `servers` creee ([`create_server`])
/// sous le verrou du jeton (`FOR UPDATE`), le meme que celui du sondage de
/// l'agent : les deux ne se croisent pas. L'existence de la ligne `servers`
/// est relue **apres** le verrou, par une instruction a part (voir
/// [`around`]) : celle que le sondage a creee pendant l'attente est vue.
async fn register(db: &PgPool, cas: &TrustedCas, token: Uuid) -> sqlx::Result<Registration> {
    let mut tx = db.begin().await?;
    let row: Option<IssuedRow> = sqlx::query_as(
        "SELECT t.server_id, t.server_name, t.cert_pem, t.spki_sha256 \
         FROM join_tokens t WHERE t.id = $1 AND t.issued_at IS NOT NULL FOR UPDATE",
    )
    .bind(token)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((server, name, cert_pem, key)) = row else {
        return Ok(Registration::Skipped);
    };
    let registered: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM servers WHERE id = $1)")
            .bind(server)
            .fetch_one(&mut *tx)
            .await?;
    if registered {
        return Ok(Registration::Already);
    }
    let (Some(cert_pem), Some(key)) = (cert_pem, key) else {
        return Ok(Registration::Skipped);
    };
    let outcome = create_server(&mut tx, cas, token, server, &name, &cert_pem, &key).await?;
    tx.commit().await?;
    Ok(outcome)
}

/// Releve des enrolements (toutes les 2 s, [`run`]) : cree la ligne
/// `servers` de chaque jeton emis par le signataire et encore sans serveur
/// (certificat lu dans `join_tokens.cert_pem`, ecrit par le signataire
/// dans la transaction qui l'emet, verifie avant usage). Rend le nombre de
/// serveurs crees.
pub async fn collect_enrollments(state: &AppState) -> Result<usize, sqlx::Error> {
    let tokens: Vec<Uuid> = sqlx::query_scalar(
        "SELECT t.id FROM join_tokens t \
         WHERE t.issued_at IS NOT NULL AND t.cert_pem IS NOT NULL \
           AND NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = t.server_id) \
         ORDER BY t.issued_at LIMIT $1",
    )
    .bind(COLLECT_BATCH)
    .fetch_all(&state.db)
    .await?;
    if tokens.is_empty() {
        return Ok(0);
    }
    let config_dir = state.cfg.config_dir.clone();
    let cas = match tokio::task::spawn_blocking(move || TrustedCas::load(&config_dir)).await {
        Ok(Ok(cas)) => cas,
        Ok(Err(e)) => {
            tracing::error!("releve des enrolements : CA de l'instance illisibles : {e}");
            return Ok(0);
        }
        Err(e) => {
            tracing::error!("releve des enrolements : lecture des CA interrompue : {e}");
            return Ok(0);
        }
    };
    // Un jeton en erreur (base) n'arrete pas le passage : les autres sont
    // releves, lui le sera au passage suivant.
    let mut registered = 0;
    for token in tokens {
        match register(&state.db, &cas, token).await {
            Ok(Registration::Registered) => registered += 1,
            Ok(_) => {}
            Err(e) => tracing::warn!(token_id = %token, "releve d'un enrolement : {e}"),
        }
    }
    Ok(registered)
}

/// Vrai tant que l'ecoute d'enrolement doit rester ouverte quand l'acces
/// direct est ferme : un jeton peut encore aboutir ([`has_usable_tokens`]),
/// ou son certificat, emis dans le delai de grace, n'a pas encore servi
/// (aucune connexion de l'agent au lien) : l'agent qui sonde doit pouvoir
/// le relever.
pub async fn listener_needed(db: &PgPool) -> Result<bool, sqlx::Error> {
    if has_usable_tokens(db).await? {
        return Ok(true);
    }
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM join_tokens t \
                        WHERE t.cert_pem IS NOT NULL \
                          AND t.expires_at > now() - make_interval(secs => $1) \
                          AND NOT EXISTS (SELECT 1 FROM servers s \
                                          WHERE s.id = t.server_id \
                                            AND (s.last_seen_at IS NOT NULL \
                                                 OR s.revoked_at IS NOT NULL)))",
    )
    .bind(ENROLL_GRACE.as_secs_f64())
    .fetch_one(db)
    .await
}

/// Boucle de releve, toutes les `every` jusqu'a `stop` : enrolements
/// emis enregistres ([`collect_enrollments`]), jetons expires purges (de
/// temps en temps), et `open` tenu a [`listener_needed`] (ouverture de
/// l'ecoute d'enrolement). Une erreur est journalisee et n'arrete rien ;
/// `open` garde alors sa valeur.
pub async fn run(
    state: AppState,
    open: tokio::sync::watch::Sender<bool>,
    every: Duration,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    let mut passes: u32 = 0;
    loop {
        match collect_enrollments(&state).await {
            Ok(0) => {}
            Ok(n) => tracing::info!("{n} serveur(s) distant(s) enregistre(s)"),
            Err(e) => tracing::warn!("releve des enrolements : {e}"),
        }
        if passes.is_multiple_of(PURGE_EVERY) {
            let purged = match state.db.acquire().await {
                Ok(mut conn) => purge(&mut conn).await,
                Err(e) => Err(e),
            };
            if let Err(e) = purged {
                tracing::warn!("purge des jetons de jonction : {e}");
            }
        }
        passes = passes.wrapping_add(1);
        match listener_needed(&state.db).await {
            Ok(needed) => {
                open.send_if_modified(|current| {
                    let changed = *current != needed;
                    *current = needed;
                    changed
                });
            }
            Err(e) => tracing::warn!("jetons de jonction utilisables : {e}"),
        }
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_prefixed_random_and_long() {
        let a = generate().unwrap();
        let b = generate().unwrap();
        assert!(a.starts_with(JOIN_TOKEN_PREFIX));
        assert_eq!(a.len(), JOIN_TOKEN_PREFIX.len() + TOKEN_B64_LEN);
        assert!(valid_token(&a));
        assert_ne!(*a, *b);
    }

    #[test]
    fn server_names() {
        assert_eq!(clean_server_name(" web-1.eu_2 "), Ok("web-1.eu_2".into()));
        assert_eq!(clean_server_name(&"a".repeat(64)), Ok("a".repeat(64)));
        assert_eq!(clean_server_name("9.a-b"), Ok("9.a-b".into()));
        for bad in [
            "",
            "  ",
            "a b",
            "é",
            "a/b",
            "a\tb",
            ".",
            "..",
            "-x",
            "--join",
            ".hidden",
            "_x",
            &"a".repeat(65),
        ] {
            assert_eq!(clean_server_name(bad), Err(NameError::Invalid), "{bad:?}");
        }
        for reserved in ["local", "LOCAL", " Local "] {
            assert_eq!(clean_server_name(reserved), Err(NameError::Reserved));
        }
    }

    fn cfg(bind: &str, ip: Option<&str>) -> Config {
        let mut c = Config::from_lookup(|name| match name {
            "CIPHERA_DATABASE_URL" => Some("postgres://u:p@127.0.0.1/c".into()),
            _ => None,
        })
        .unwrap();
        c.agent_link_bind = bind.parse().unwrap();
        c.public_ip = ip.map(|i| i.parse().unwrap());
        c
    }

    #[test]
    fn link_checks() {
        use LinkRefusal::*;
        let v4 = "203.0.113.7";
        let v6 = "2001:db8::7";
        for (bind, ip, expected) in [
            ("127.0.0.1", Some(v4), Err(Loopback)),
            ("::1", Some(v4), Err(Loopback)),
            ("0.0.0.0", None, Err(PublicIpUnknown)),
            ("0.0.0.0", Some("127.0.0.1"), Err(PublicIpUnknown)),
            ("0.0.0.0", Some("169.254.1.1"), Err(PublicIpUnknown)),
            ("0.0.0.0", Some("255.255.255.255"), Err(PublicIpUnknown)),
            ("0.0.0.0", Some("224.0.0.1"), Err(PublicIpUnknown)),
            ("0.0.0.0", Some("0.0.0.0"), Err(PublicIpUnknown)),
            ("::", Some("::1"), Err(PublicIpUnknown)),
            ("::", Some("fe80::1"), Err(PublicIpUnknown)),
            ("0.0.0.0", Some(v4), Ok(())),
            ("0.0.0.0", Some(v6), Err(PublicIpNotIpv4)),
            ("::", Some(v4), Ok(())),
            ("::", Some(v6), Err(PublicIpNotIpv4)),
            ("10.0.0.2", Some(v4), Ok(())),
            ("10.0.0.2", Some(v6), Err(PublicIpNotIpv4)),
            ("2001:db8::1", Some(v6), Err(PublicIpNotIpv4)),
            ("2001:db8::1", Some(v4), Err(FamilyMismatch)),
        ] {
            let got = check_link(&cfg(bind, ip)).map(|_| ());
            assert_eq!(got, expected, "{bind} / {ip:?}");
        }
    }

    const CURL: &str = "curl --proto '=https' --tlsv1.2 -fsSL";

    #[test]
    fn command_uses_a_safe_https_installer_origin() {
        for origin in [
            "https://get.ciphera.ch",
            "https://mirror.example:8443",
            "https://10.0.0.5",
        ] {
            assert_eq!(
                install_command(origin),
                format!("{CURL} {origin}/install.sh | sudo sh -s -- --join-prompt")
            );
        }
        let fallback =
            format!("{CURL} https://get.ciphera.ch/install.sh | sudo sh -s -- --join-prompt");
        for hostile in [
            "http://127.0.0.1:9",
            "https://",
            "https://mirror.example/",
            "https://mirror.example/path",
            "https://Mirror.example",
            "https://a.example;rm -rf /",
            "https://a.example rm",
            "https://$(id).example",
            "https://`id`.example",
            "https://a.example'",
            "https://a.example\"",
            "https://a.example\nid",
            "https://[2001:db8::1]:8443",
            "https://u@a.example",
            "https://a.example:",
            "https://a.example:0",
            "https://a.example:99999",
            "https://a.example:80:80",
            "https://-a.example",
            "https://.example",
            "https://a.example#x",
            "https://a.example?x",
            " https://a.example",
        ] {
            assert!(!installer_origin_ok(hostile), "{hostile:?}");
            assert_eq!(install_command(hostile), fallback, "{hostile:?}");
        }
        assert!(installer_origin_ok(DEFAULT_INSTALLER_ORIGIN));
    }

    #[test]
    fn panel_urls_are_canonical() {
        let url = panel_url("203.0.113.7".parse().unwrap(), 8443);
        assert_eq!(url, "https://203.0.113.7:8443");
        assert!(valid_panel_url(&url));
        assert!(!valid_panel_url("https://0.0.0.0:8443"));
    }
}
