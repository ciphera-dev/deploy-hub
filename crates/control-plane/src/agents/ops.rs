//! Actions serveur cote panneau (tache 13) : envoi, suivi et issue des
//! actions root d'un noeud (redemarrage, mises a jour, cles SSH, mot de
//! passe root) et renouvellement force du certificat d'un agent.
//!
//! - **Une action a la fois par serveur** : la ligne `server_ops` est creee
//!   en `sent` ; l'index partiel `server_ops_one_in_progress` (migration
//!   0046) refuse une seconde action en cours (`OpError::InProgress`).
//! - **Ordres signes au moment de l'envoi** ([`start`]) : `OpSigner::order`
//!   avec le `server_id` de la base, l'`op_id` de la ligne (v4 tire a la
//!   creation, envoye aussitot) et l'echeance de `OP_TTL` (10 min, sous
//!   [`OP_TIMEOUT`]). Aucun `ServerOp` non signe n'est envoye : sans
//!   signataire, refus ([`OpError::SignerUnavailable`]) ; agent en v6 ou v7
//!   (qui ne lit pas `SignedServerOp`) : [`OpError::Outdated`].
//! - **Resultats** ([`record_result`]) : seulement pour une action `sent`
//!   du serveur qui repond ; une issue en double, d'un autre serveur ou
//!   apres une issue finale (rejeu, `no_reply`) est ignoree. Ils viennent
//!   de l'agent, sans preuve de root : l'API les presente comme « rapportes
//!   par le serveur ». Textes nettoyes et tronques a [`MAX_DETAIL`] octets
//!   (frontiere UTF-8).
//! - **Sans reponse** ([`expire_stale`]) : `sent` depuis plus de
//!   [`OP_TIMEOUT`] passe en `no_reply` (panneau arrete pendant l'action,
//!   reponse perdue).
//! - **Mise a jour de l'agent** ([`reconcile_agent_update`]) : l'assistant
//!   root peut repondre `failed` apres 30 min alors que l'updater finit ;
//!   la version rapportee par l'agent a sa reconnexion conclut l'action.
//!   Jamais une action que le panneau n'a pas pu transmettre, et une mise a
//!   jour vers la version deja installee est refusee a la demande
//!   ([`OpError::AlreadyOnVersion`]).
//! - **Mot de passe root** ([`RootPasswords`]) : jamais en base, ni dans
//!   `detail`, ni dans les journaux ; garde en memoire (`Zeroizing`)
//!   jusqu'a la premiere lecture par le compte qui l'a demande (lecture
//!   auditee `server.op.root_password.read`, sans le secret), au plus
//!   [`PASSWORD_TTL`]. Les issues passent par un canal dedie
//!   (`AgentRegistry::take_op_results`, un seul consommateur), jamais par la
//!   diffusion commune : ni clone par abonne, ni copie gardee dans l'anneau
//!   de diffusion. Copies non effacables par le panneau : tampons de
//!   reception QUIC (rustls/quinn), trame postcard lue par `codec` (le
//!   `Vec<u8>` decode n'est pas remis a zero), chaine JSON de la reponse
//!   HTTP et tampons de hyper. Perdu (jamais rendu) si le canal est plein,
//!   si l'enregistrement en base echoue, si le panneau redemarre, ou s'il
//!   n'est pas lu dans [`PASSWORD_TTL`] : le root du noeud a alors un mot de
//!   passe que personne ne connait, il faut relancer la reinitialisation.
//! - **Redemarrage** : confirme par l'issue `Done` de l'assistant root
//!   seulement ; le protocole ne transporte pas d'identifiant de demarrage
//!   (`boot_id`) qui permettrait de verifier le redemarrage reel.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, UNIX_EPOCH};

use proto::{ServerOp, ServerOpOutcome};
use serde_json::json;
use shared::ids::ServerId;
use sqlx::{PgConnection, PgPool};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::agents::registry::{OpResult, SendError};
use crate::agents::servers;
use crate::state::AppState;

/// Au-dela, une action encore `sent` devient `no_reply` (le plus long
/// delai de l'assistant root, 30 min, plus une marge).
pub const OP_TIMEOUT: Duration = Duration::from_secs(35 * 60);
/// Mot de passe root non lu par le demandeur : efface au bout de ce delai.
pub const PASSWORD_TTL: Duration = Duration::from_secs(10 * 60);
/// Longueur maximale (octets) de `server_ops.detail`.
pub const MAX_DETAIL: usize = 4096;
/// Periode du balayage (actions sans reponse, mots de passe non lus).
const SWEEP_EVERY: Duration = Duration::from_secs(30);
/// Fenetre de rapprochement d'une mise a jour de l'agent avec la version
/// rapportee a la reconnexion.
const RECONCILE_WINDOW: Duration = Duration::from_secs(2 * 60 * 60);
/// Protocole qui lit les ordres signes (`ControlToAgent::SignedServerOp`).
const SIGNED_OPS_VERSION: u16 = 8;

/// Genre d'action (`server_ops.kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Reboot,
    SystemUpdate,
    AgentUpdate,
    SshKeys,
    ResetRootPassword,
    RenewCert,
}

impl OpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reboot => "reboot",
            Self::SystemUpdate => "system_update",
            Self::AgentUpdate => "agent_update",
            Self::SshKeys => "ssh_keys",
            Self::ResetRootPassword => "reset_root_password",
            Self::RenewCert => "renew_cert",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "reboot" => Self::Reboot,
            "system_update" => Self::SystemUpdate,
            "agent_update" => Self::AgentUpdate,
            "ssh_keys" => Self::SshKeys,
            "reset_root_password" => Self::ResetRootPassword,
            "renew_cert" => Self::RenewCert,
            _ => return None,
        })
    }

    /// Genre de l'action `op` (match exhaustif).
    pub fn of(op: &ServerOp) -> Self {
        match op {
            ServerOp::Reboot => Self::Reboot,
            ServerOp::SystemUpdate => Self::SystemUpdate,
            ServerOp::AgentUpdate { .. } => Self::AgentUpdate,
            ServerOp::SetSshKeys { .. } => Self::SshKeys,
            ServerOp::ResetRootPassword => Self::ResetRootPassword,
        }
    }

    /// Action executee par l'assistant root du noeud (ordre signe), par
    /// opposition au renouvellement du certificat, fait par le panneau.
    pub fn is_node_op(self) -> bool {
        self != Self::RenewCert
    }
}

/// Action refusee ou impossible.
#[derive(Debug)]
pub enum OpError {
    NotFound,
    Revoked,
    /// Serveur du plan de controle : pas d'assistant root.
    LocalServer,
    /// Agent non connecte.
    Offline,
    /// Agent qui ne lit pas les ordres signes (protocole < 8).
    Outdated,
    /// Une action est deja en cours sur ce serveur.
    InProgress,
    /// Mise a jour de l'agent vers la version qu'il rapporte deja.
    AlreadyOnVersion,
    /// Cle de signature des ordres indisponible : aucun ordre n'est envoye.
    SignerUnavailable,
    /// Pas de signataire de certificats (lien agents non demarre).
    RenewalUnavailable,
    /// Certificat presente par l'agent inconnu (connexion sans QUIC).
    CertificateUnknown,
    /// File d'envoi de l'agent pleine.
    Busy,
    Db(sqlx::Error),
    /// Signature impossible (action hors limites).
    Sign(String),
}

impl From<sqlx::Error> for OpError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("serveur introuvable"),
            Self::Revoked => f.write_str("serveur revoque"),
            Self::LocalServer => f.write_str("serveur du plan de controle"),
            Self::Offline => f.write_str("agent non connecte"),
            Self::Outdated => f.write_str("agent a mettre a jour"),
            Self::InProgress => f.write_str("action deja en cours"),
            Self::AlreadyOnVersion => f.write_str("agent deja dans cette version"),
            Self::SignerUnavailable => f.write_str("cle de signature des ordres indisponible"),
            Self::RenewalUnavailable => f.write_str("signataire de certificats indisponible"),
            Self::CertificateUnknown => f.write_str("certificat de l'agent inconnu"),
            Self::Busy => f.write_str("file d'envoi de l'agent pleine"),
            Self::Db(e) => write!(f, "base de donnees : {e}"),
            Self::Sign(e) => write!(f, "signature : {e}"),
        }
    }
}

impl std::error::Error for OpError {}

/// Mots de passe root rendus par les noeuds, en memoire seulement, par
/// action : rendus une fois au compte qui a demande l'action, puis
/// effaces (`Zeroizing`), ou effaces apres [`PASSWORD_TTL`].
#[derive(Clone, Default)]
pub struct RootPasswords(Arc<Mutex<HashMap<Uuid, Held>>>);

struct Held {
    actor: Option<Uuid>,
    password: Zeroizing<String>,
    since: Instant,
}

impl fmt::Debug for RootPasswords {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootPasswords").finish_non_exhaustive()
    }
}

impl RootPasswords {
    fn held(&self) -> MutexGuard<'_, HashMap<Uuid, Held>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Garde `password` pour l'action `op_id` du compte `actor` (aussi pour
    /// le rendre si l'audit de sa lecture echoue).
    pub fn put(&self, op_id: Uuid, actor: Option<Uuid>, password: Zeroizing<String>) {
        self.held().insert(
            op_id,
            Held {
                actor,
                password,
                since: Instant::now(),
            },
        );
    }

    fn forget(&self, op_id: Uuid) {
        self.held().remove(&op_id);
    }

    /// Mot de passe de l'action `op_id`, une seule fois, et seulement pour
    /// le compte qui l'a demandee (`reader`) : un autre compte ne le voit
    /// pas et ne le consomme pas.
    pub fn take(&self, op_id: Uuid, reader: Uuid) -> Option<Zeroizing<String>> {
        let mut held = self.held();
        if held.get(&op_id)?.actor != Some(reader) {
            return None;
        }
        held.remove(&op_id).map(|h| h.password)
    }

    /// Efface les mots de passe gardes depuis plus de `ttl`. Renvoie le
    /// nombre efface.
    pub fn purge(&self, ttl: Duration) -> usize {
        let mut held = self.held();
        let before = held.len();
        held.retain(|_, h| h.since.elapsed() < ttl);
        before - held.len()
    }
}

/// Texte d'un noeud ou d'une erreur, pret pour `detail` : caracteres de
/// controle et de format retires, coupe a [`MAX_DETAIL`] octets sur une
/// frontiere UTF-8.
pub fn detail_text(text: &str) -> Option<String> {
    servers::clean(text).map(|t| truncate(&t, MAX_DETAIL).to_string())
}

fn truncate(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Version demandee a `agent_update` : `vX.Y.Z` (chiffres, 9 au plus par
/// nombre), la forme qu'accepte l'assistant root.
pub fn valid_version(version: &str) -> bool {
    let Some(rest) = version.strip_prefix('v') else {
        return false;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| (1..=9).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Serveur vise par une action.
#[derive(sqlx::FromRow)]
struct Target {
    control: bool,
    revoked: bool,
    agent_version: Option<String>,
}

/// Version rapportee par un agent (`0.3.0` ou `v0.3.0`), sous la forme
/// `vX.Y.Z` des demandes ; `None` si elle n'a pas cette forme.
fn reported_version(text: &str) -> Option<String> {
    let text = text.trim();
    let version = format!("v{}", text.strip_prefix('v').unwrap_or(text));
    valid_version(&version).then_some(version)
}

/// Controles d'une action `kind` sur `server` (`version` : celle visee par
/// `agent_update`), avant toute ecriture (et avant le step-up : une
/// demande refusee ne coute aucun essai). Refaits par [`start`] et
/// [`renew_cert`] ; l'index de la base reste le filet de l'action unique.
pub async fn check(
    state: &AppState,
    server: ServerId,
    kind: OpKind,
    version: Option<&str>,
) -> Result<(), OpError> {
    let target: Option<Target> = sqlx::query_as(
        "SELECT role = 'control' AS control, revoked_at IS NOT NULL AS revoked, agent_version \
         FROM servers WHERE id = $1",
    )
    .bind(server)
    .fetch_optional(&state.db)
    .await?;
    let target = target.ok_or(OpError::NotFound)?;
    if target.revoked {
        return Err(OpError::Revoked);
    }
    if kind.is_node_op() && target.control {
        return Err(OpError::LocalServer);
    }
    // Deja dans cette version : l'action serait conclue `done` a la
    // prochaine reconnexion sans que rien n'ait ete fait.
    if let Some(wanted) = version
        && target
            .agent_version
            .as_deref()
            .and_then(reported_version)
            .as_deref()
            == Some(wanted)
    {
        return Err(OpError::AlreadyOnVersion);
    }
    let Some(version) = state.agents.version(server) else {
        return Err(OpError::Offline);
    };
    if kind.is_node_op() {
        if version < SIGNED_OPS_VERSION {
            return Err(OpError::Outdated);
        }
        if state.ops_signer.is_none() {
            return Err(OpError::SignerUnavailable);
        }
    } else {
        if state.renewals.is_none() {
            return Err(OpError::RenewalUnavailable);
        }
        if state.agents.leaf(server).is_none() {
            return Err(OpError::CertificateUnknown);
        }
    }
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM server_ops WHERE server_id = $1 AND status = 'sent')",
    )
    .bind(server)
    .fetch_one(&state.db)
    .await?;
    if running {
        return Err(OpError::InProgress);
    }
    Ok(())
}

/// Ligne `sent` et audit `server.op.<kind>`, dans une transaction. La
/// seconde action en cours d'un serveur echoue sur l'index partiel.
async fn insert(
    db: &PgPool,
    server: ServerId,
    actor: Uuid,
    kind: OpKind,
    version: Option<&str>,
) -> Result<Uuid, OpError> {
    let mut tx = db.begin().await?;
    let op_id = record_sent(&mut tx, server, actor, kind, version).await?;
    tx.commit().await?;
    Ok(op_id)
}

/// Ligne `sent` et audit `server.op.<kind>` sur `tx` (dans la
/// transaction de l'appelant, qui peut y joindre ses propres ecritures :
/// depot des cles SSH). [`OpError::InProgress`] si une action est deja en
/// cours (index partiel) : l'appelant annule sa transaction.
pub async fn record_sent(
    tx: &mut PgConnection,
    server: ServerId,
    actor: Uuid,
    kind: OpKind,
    version: Option<&str>,
) -> Result<Uuid, OpError> {
    let op_id = Uuid::new_v4();
    let inserted = sqlx::query(
        "INSERT INTO server_ops (id, server_id, kind, actor_id, status, version) \
         VALUES ($1, $2, $3, $4, 'sent', $5)",
    )
    .bind(op_id)
    .bind(server)
    .bind(kind.as_str())
    .bind(actor)
    .bind(version)
    .execute(&mut *tx)
    .await;
    match inserted {
        Ok(_) => {}
        Err(e)
            if e.as_database_error().and_then(|d| d.constraint())
                == Some("server_ops_one_in_progress") =>
        {
            return Err(OpError::InProgress);
        }
        Err(e) => return Err(e.into()),
    }
    let mut detail = json!({ "server_id": server, "op_id": op_id });
    if let Some(version) = version {
        detail["version"] = json!(version);
    }
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, $3, 'server', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(format!("server.op.{}", kind.as_str()))
    .bind(detail)
    .execute(&mut *tx)
    .await?;
    Ok(op_id)
}

/// Ligne d'audit (cible `server`) hors transaction : lecture du mot de
/// passe root, refus d'un privilege reserve. `detail` ne contient jamais de
/// secret.
pub async fn audit(
    db: &PgPool,
    actor: Uuid,
    action: &str,
    detail: serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, $3, 'server', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(detail)
    .execute(db)
    .await?;
    Ok(())
}

/// Tentatives de [`finish`] apres un envoi impossible : la ligne ne doit
/// pas rester `sent` (le serveur serait bloque [`OP_TIMEOUT`]).
const FINISH_ATTEMPTS: u32 = 3;

/// Issue posee par le panneau (envoi impossible, renouvellement) sur une
/// action encore `sent`, reessayee [`FINISH_ATTEMPTS`] fois. En dernier
/// recours la ligne reste `sent` et [`expire_stale`] la conclura.
pub(crate) async fn finish_retrying(db: &PgPool, op_id: Uuid, status: &str, detail: &str) {
    for attempt in 1..=FINISH_ATTEMPTS {
        match finish(db, op_id, status, Some(detail)).await {
            Ok(()) => return,
            Err(e) if attempt < FINISH_ATTEMPTS => {
                tracing::warn!(%op_id, "issue d'action non enregistree (essai {attempt}) : {e}");
                tokio::time::sleep(Duration::from_millis(200 * u64::from(attempt))).await;
            }
            Err(e) => tracing::error!(
                %op_id,
                "issue d'action non enregistree, conclue sans reponse au prochain balayage : {e}"
            ),
        }
    }
}

/// Issue posee par le panneau (envoi impossible, renouvellement) sur une
/// action encore `sent`.
async fn finish(
    db: &PgPool,
    op_id: Uuid,
    status: &str,
    detail: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE server_ops SET status = $2, detail = $3, finished_at = now() \
         WHERE id = $1 AND status = 'sent'",
    )
    .bind(op_id)
    .bind(status)
    .bind(detail.and_then(detail_text))
    .execute(db)
    .await?;
    Ok(())
}

/// Envoie l'action `op` au noeud `server` pour le compte `actor` : ligne
/// `sent` et audit, puis ordre signe maintenant et mis dans la file de
/// l'agent. Envoi impossible : l'action finit `failed` et l'erreur est
/// rendue.
pub async fn start(
    state: &AppState,
    server: ServerId,
    actor: Uuid,
    op: ServerOp,
) -> Result<Uuid, OpError> {
    let kind = OpKind::of(&op);
    let version = match &op {
        ServerOp::AgentUpdate { version } => Some(version.as_str()),
        _ => None,
    };
    check(state, server, kind, version).await?;
    if state.ops_signer.is_none() {
        return Err(OpError::SignerUnavailable);
    }
    let op_id = insert(&state.db, server, actor, kind, version).await?;
    match dispatch(state, server, op_id, &op) {
        Ok(()) => Ok(op_id),
        Err(e) => {
            // L'erreur d'envoi est rendue meme si l'issue n'a pas pu etre
            // ecrite (voir `finish_retrying`).
            finish_retrying(&state.db, op_id, "failed", &unsent_detail(&e)).await;
            Err(e)
        }
    }
}

/// Signe l'action `op` (ligne `op_id` deja `sent`) maintenant et la met
/// dans la file de l'agent de `server`. En cas d'erreur, l'appelant conclut
/// la ligne (`failed`, [`unsent_detail`]).
pub fn dispatch(
    state: &AppState,
    server: ServerId,
    op_id: Uuid,
    op: &ServerOp,
) -> Result<(), OpError> {
    let signer = state
        .ops_signer
        .as_ref()
        .ok_or(OpError::SignerUnavailable)?;
    // Signe a l'envoi, jamais avant : l'echeance court a partir d'ici.
    let now = state
        .clock
        .now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let sent = match signer.order(server.0, op_id, op, now) {
        Ok(msg) => state.agents.send(server, msg).map_err(|e| match e {
            SendError::NotConnected => OpError::Offline,
            SendError::Unsupported => OpError::Outdated,
            SendError::Busy => OpError::Busy,
        }),
        Err(e) => Err(OpError::Sign(e.to_string())),
    };
    match &sent {
        Ok(()) => tracing::info!(
            server_id = %server,
            %op_id,
            kind = OpKind::of(op).as_str(),
            "action serveur envoyee"
        ),
        Err(e) => tracing::warn!(server_id = %server, %op_id, "action serveur non envoyee : {e}"),
    }
    sent
}

/// Motif d'une action conclue `failed` parce que l'ordre n'a pas pu etre
/// transmis.
pub fn unsent_detail(e: &OpError) -> String {
    format!("Ordre non transmis à l'agent : {e}.")
}

/// Renouvellement force du certificat de l'agent de `server` : demande au
/// signataire root pour le certificat presente sur la connexion en cours,
/// quelle que soit sa date ; le nouveau certificat (meme cle) est envoye a
/// l'agent par le chemin ordinaire. L'action est conclue par le panneau.
pub async fn renew_cert(state: &AppState, server: ServerId, actor: Uuid) -> Result<Uuid, OpError> {
    check(state, server, OpKind::RenewCert, None).await?;
    let renewals = state.renewals.clone().ok_or(OpError::RenewalUnavailable)?;
    let leaf = state
        .agents
        .leaf(server)
        .ok_or(OpError::CertificateUnknown)?;
    let op_id = insert(&state.db, server, actor, OpKind::RenewCert, None).await?;
    // Ecriture de fichier sous le verrou des demandes : hors des fils
    // d'execution async.
    let requested =
        tokio::task::spawn_blocking(move || renewals.request_agent_forced(server, &leaf))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
    let (status, detail) = match requested {
        Ok(true) => (
            "done",
            "Renouvellement demandé au signataire ; le nouveau certificat sera envoyé à l'agent.",
        ),
        Ok(false) => (
            "done",
            "Une demande de renouvellement était déjà en attente pour cet agent.",
        ),
        Err(e) => {
            tracing::error!(server_id = %server, %op_id, "renouvellement du certificat non demande : {e}");
            ("failed", "Demande au signataire impossible.")
        }
    };
    finish_retrying(&state.db, op_id, status, detail).await;
    Ok(op_id)
}

/// Action `sent` verrouillee pour son issue.
#[derive(sqlx::FromRow)]
struct Running {
    kind: String,
    actor_id: Option<Uuid>,
}

/// Issue `outcome` rapportee par l'agent de `server` pour l'action
/// `op_id`. Vrai si elle a conclu l'action ; faux (ignoree) si l'action
/// n'est pas une action `sent` de ce serveur : inconnue, d'un autre
/// serveur, deja conclue (doublon, rejeu, `no_reply`).
pub async fn record_result(
    state: &AppState,
    server: ServerId,
    op_id: Uuid,
    outcome: ServerOpOutcome,
) -> Result<bool, sqlx::Error> {
    let mut tx = state.db.begin().await?;
    let running: Option<Running> = sqlx::query_as(
        "SELECT kind, actor_id FROM server_ops \
         WHERE id = $1 AND server_id = $2 AND status = 'sent' FOR UPDATE",
    )
    .bind(op_id)
    .bind(server)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(running) = running else {
        tracing::info!(server_id = %server, %op_id, "issue d'action ignoree (inconnue, autre serveur ou deja conclue)");
        return Ok(false);
    };
    let password_op = running.kind == OpKind::ResetRootPassword.as_str();
    let mut password = None;
    let (status, detail) = match outcome {
        ServerOpOutcome::Done if password_op => (
            "failed",
            Some("Le serveur n'a pas rendu de mot de passe.".to_string()),
        ),
        ServerOpOutcome::Done => ("done", None),
        ServerOpOutcome::RootPassword(secret) if password_op => {
            password = Some(secret);
            (
                "done",
                Some(
                    "Nouveau mot de passe root rendu par le serveur, affiché une seule fois à \
                     la personne qui l'a demandé."
                        .to_string(),
                ),
            )
        }
        // Issue sans rapport avec l'action : jamais gardee (ni le texte).
        ServerOpOutcome::RootPassword(_) => (
            "failed",
            Some("Issue inattendue rapportée par le serveur.".to_string()),
        ),
        ServerOpOutcome::Refused(text) => ("refused", detail_text(&text)),
        ServerOpOutcome::Failed(text) => ("failed", detail_text(&text)),
    };
    sqlx::query(
        "UPDATE server_ops SET status = $2, detail = $3, finished_at = now(), \
         reported_by_server = true WHERE id = $1",
    )
    .bind(op_id)
    .bind(status)
    .bind(detail)
    .execute(&mut *tx)
    .await?;
    // Depot de cles reussi : les cles supprimees avant sa demande sont
    // retirees du noeud, le marqueur « a resynchroniser » tombe. Une
    // suppression posterieure a la demande le garde.
    if status == "done" && running.kind == OpKind::SshKeys.as_str() {
        sqlx::query(
            "UPDATE servers SET ssh_keys_resync_at = NULL WHERE id = $1 \
             AND ssh_keys_resync_at <= (SELECT created_at FROM server_ops WHERE id = $2)",
        )
        .bind(server)
        .bind(op_id)
        .execute(&mut *tx)
        .await?;
    }
    // Garde avant la validation : l'action n'est jamais vue `done` sans
    // son mot de passe ; retire si la validation echoue.
    let holds = password.is_some();
    if let Some(secret) = password {
        state.root_passwords.put(op_id, running.actor_id, secret);
    }
    if let Err(e) = tx.commit().await {
        if holds {
            state.root_passwords.forget(op_id);
        }
        return Err(e);
    }
    tracing::info!(server_id = %server, %op_id, status, "issue d'action serveur rapportee par l'agent");
    Ok(true)
}

/// Actions `sent` depuis plus de [`OP_TIMEOUT`] : `no_reply`. Renvoie le
/// nombre d'actions conclues.
pub async fn expire_stale(db: &PgPool) -> Result<u64, sqlx::Error> {
    let n = sqlx::query(
        "UPDATE server_ops SET status = 'no_reply', finished_at = now(), \
         detail = 'Aucune réponse du serveur dans le délai.' \
         WHERE status = 'sent' AND created_at < now() - make_interval(secs => $1)",
    )
    .bind(OP_TIMEOUT.as_secs_f64())
    .execute(db)
    .await?
    .rows_affected();
    Ok(n)
}

/// Agent de `server` revenu en version `agent_version` (`NodeInfo`, a la
/// reconnexion) : sa derniere mise a jour demandee (moins de 2 h), si elle
/// visait cette version et n'est pas deja `done` ou `refused`, est conclue
/// `done`. Jamais une action que le panneau n'a pas transmise (`failed`
/// pose par le panneau, `reported_by_server` faux) : l'agent n'a pas pu la
/// faire. Vrai si une action a ete conclue.
pub async fn reconcile_agent_update(
    db: &PgPool,
    server: ServerId,
    agent_version: &str,
) -> Result<bool, sqlx::Error> {
    let Some(reported) = reported_version(agent_version) else {
        return Ok(false);
    };
    let detail = format!("Version {reported} rapportée par l'agent à sa reconnexion.");
    let n = sqlx::query(
        "UPDATE server_ops SET status = 'done', finished_at = now(), detail = $3, \
         reported_by_server = true \
         WHERE id = (SELECT id FROM server_ops \
                     WHERE server_id = $1 AND kind = 'agent_update' \
                       AND created_at > now() - make_interval(secs => $4) \
                     ORDER BY created_at DESC LIMIT 1) \
           AND status IN ('sent', 'failed', 'no_reply') AND version = $2 \
           AND NOT (status = 'failed' AND NOT reported_by_server)",
    )
    .bind(server)
    .bind(&reported)
    .bind(detail)
    .bind(RECONCILE_WINDOW.as_secs_f64())
    .execute(db)
    .await?
    .rows_affected();
    Ok(n == 1)
}

/// Suivi des actions jusqu'a l'arret : issues des agents
/// (`ServerOpResult`, canal dedie `AgentRegistry::take_op_results`,
/// [`record_result`]) et, toutes les 30 s, actions sans reponse
/// ([`expire_stale`]) et mots de passe non lus effaces.
pub async fn run(
    state: AppState,
    mut results: mpsc::Receiver<OpResult>,
    mut stop: watch::Receiver<bool>,
) {
    let mut sweep = tokio::time::interval(SWEEP_EVERY);
    sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if *stop.borrow() {
            break;
        }
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            _ = sweep.tick() => {
                match expire_stale(&state.db).await {
                    Ok(0) => {}
                    Ok(n) => tracing::warn!("{n} action(s) serveur sans reponse"),
                    Err(e) => tracing::error!("actions serveur sans reponse non balayees : {e}"),
                }
                let purged = state.root_passwords.purge(PASSWORD_TTL);
                if purged > 0 {
                    tracing::info!("{purged} mot(s) de passe root non lu(s) efface(s)");
                }
            }
            // Canal ferme (registre remplace) : le balayage continue.
            Some((server, op_id, outcome)) = results.recv() => {
                if let Err(e) = record_result(&state, server, op_id, outcome).await {
                    tracing::error!(server_id = %server, %op_id, "issue d'action non enregistree : {e}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_is_cut_on_a_char_boundary_and_cleaned() {
        let long = "é".repeat(3000);
        let cut = detail_text(&long).unwrap();
        assert!(cut.len() <= MAX_DETAIL && cut.len() > MAX_DETAIL - 2);
        assert!(cut.chars().all(|c| c == 'é'));
        assert_eq!(
            detail_text("refus\u{202E}\n ligne\u{7}").as_deref(),
            Some("refus ligne")
        );
        assert_eq!(detail_text(" \u{200B} "), None);
    }

    #[test]
    fn versions_are_strict() {
        for ok in ["v0.3.0", "v12.0.104"] {
            assert!(valid_version(ok), "{ok}");
        }
        for bad in [
            "0.3.0",
            "v0.3",
            "v0.3.0.1",
            "v0.3.0-rc1",
            "v.3.0",
            "v0.3.0 ",
            "v1234567890.0.0",
            "v0.3.0;x",
            "",
        ] {
            assert!(!valid_version(bad), "{bad}");
        }
    }

    #[test]
    fn kinds_round_trip() {
        for kind in [
            OpKind::Reboot,
            OpKind::SystemUpdate,
            OpKind::AgentUpdate,
            OpKind::SshKeys,
            OpKind::ResetRootPassword,
            OpKind::RenewCert,
        ] {
            assert_eq!(OpKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(OpKind::parse("shell"), None);
    }

    #[test]
    fn root_password_is_given_once_to_its_requester() {
        let store = RootPasswords::default();
        let (op, requester, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        store.put(op, Some(requester), Zeroizing::new("secret".into()));
        assert!(store.take(op, other).is_none());
        assert_eq!(
            store.take(op, requester).as_deref().map(String::as_str),
            Some("secret")
        );
        assert!(store.take(op, requester).is_none());
        store.put(op, Some(requester), Zeroizing::new("secret".into()));
        assert_eq!(store.purge(Duration::ZERO), 1);
        assert!(store.take(op, requester).is_none());
        assert!(!format!("{store:?}").contains("secret"));
    }
}
