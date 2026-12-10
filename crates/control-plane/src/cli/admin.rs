//! `ciphera admin reset-password --email <e>` : dernier recours quand aucun
//! administrateur ne peut se connecter. Cree un lien de reinitialisation
//! (30 minutes, usage unique, liens precedents remplaces) et l'imprime ; rien
//! n'est journalise (ni jeton ni e-mail). Meme base et meme configuration
//! que le serveur.
//!
//! `ciphera admin reset-mfa <email>` : supprime le second facteur du compte
//! (TOTP, passkeys, codes de secours) et revoque ses sessions ; audite sans
//! e-mail ni secret.
//!
//! `ciphera admin reset-panel-domain` : retire le domaine du panneau quand il
//! ne repond plus (DNS change, certificat perdu). L'acces 8443 se rouvre au
//! redemarrage du service. Domaine confirme avec une GitHub App : son webhook
//! revient sur l'acces direct (8443) ; un echec est signale (a refaire a la
//! main sur GitHub) sans empecher le retrait.
//!
//! `ciphera admin clear-ip-allowlist` : vide la liste d'IP autorisees quand
//! l'adresse de l'administrateur a change. Le service la relit en quelques
//! secondes, sans redemarrage.
//!
//! `ciphera admin setup-token` : nouveau lien de l'assistant d'installation
//! (24 heures) tant qu'aucun compte n'existe (premier lien expire ou perdu).
//!
//! `ciphera admin create-join-token --name <nom>` : jeton de jonction d'un
//! serveur distant (1 h, usage unique), memes controles et meme jeton que
//! la route du panneau (`agents::enroll`), cle des ordres comprise
//! (`ops_signer_unavailable` si `tls/ops-sign.key` est absente ou
//! illisible) ; seule la chaine `cj1_...` est rendue, pour
//! `install.sh --join-prompt`. Audite `server.join_token.create.cli`, sans
//! acteur ni jeton.
//!
//! `ciphera admin list-servers` : serveurs enregistres (local, distants,
//! revoques) avec ce que la base sait de leur lien ; l'etat en ligne est
//! dans la memoire du service, donc dans le panneau seulement.
//!
//! `ciphera admin revoke-agent <id>` : revoque un serveur distant
//! (`revoked_at`, definitif ; meme fonction que le panneau,
//! `agents::servers::revoke` ; le serveur local est refuse). Le service
//! ferme sa connexion en quelques secondes
//! (`agents::transport::watch_revocations`, qui appelle
//! `AgentRegistry::disconnect`) et refuse ses poignees de main suivantes.

use std::fmt;
use std::path::Path;

use serde_json::json;
use shared::config::Config;
use shared::ids::ServerId;
use sqlx::PgPool;
use zeroize::Zeroizing;

use crate::agents::enroll;
use crate::agents::opsign::{OPS_KEY_FILE, OPS_SIGNER_UNAVAILABLE, OpSigner};
use crate::agents::servers::{self, ManageError, Revocation};
use crate::connectors::github::{self, app::GithubClient};
use crate::domain::domains::panel::{self, PanelSwitch};
use crate::http::password_reset::{self, Origin, audit};
use crate::secrets::SecretBox;
use crate::setup_token;
use crate::state::Clock;

#[derive(Debug)]
pub struct AdminError(String);

impl fmt::Display for AdminError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AdminError {}

fn database(error: sqlx::Error) -> AdminError {
    AdminError(format!("base de donnees : {error}"))
}

/// Lien de reinitialisation pour le compte de cet e-mail (casse ignoree) ;
/// absolu avec le domaine confirme du panneau ou `CIPHERA_PUBLIC_URL`.
pub async fn reset_password(db: &PgPool, cfg: &Config, email: &str) -> Result<String, AdminError> {
    let email = email.trim();
    if email.is_empty() {
        return Err(AdminError("e-mail manquant".into()));
    }
    let mut tx = db.begin().await.map_err(database)?;
    let issued = password_reset::issue(
        &mut tx,
        email,
        Clock::system().unix_secs(),
        0.0,
        Origin::Cli,
    )
    .await
    .map_err(database)?
    .ok_or_else(|| AdminError("aucun compte pour cet e-mail".into()))?;
    audit(
        &mut tx,
        None,
        "auth.password.reset_link.cli",
        json!({ "user_id": issued.user_id }),
    )
    .await
    .map_err(database)?;
    tx.commit().await.map_err(database)?;
    let public_url = PanelSwitch::load(db)
        .await
        .map_err(database)?
        .public_url(cfg);
    Ok(password_reset::link(
        public_url.as_deref(),
        issued.token.expose(),
    ))
}

/// Second facteur supprime par `reset-mfa`.
#[derive(Debug, PartialEq, Eq)]
pub struct MfaReset {
    pub totp: u64,
    pub passkeys: u64,
    pub recovery_codes: u64,
    pub sessions_revoked: u64,
}

/// Remet a zero le second facteur du compte de cet e-mail (casse ignoree) et
/// revoque ses sessions ; commande de secours (root, sur le serveur).
pub async fn reset_mfa(db: &PgPool, email: &str) -> Result<MfaReset, AdminError> {
    let email = email.trim();
    if email.is_empty() {
        return Err(AdminError("e-mail manquant".into()));
    }
    let mut tx = db.begin().await.map_err(database)?;
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE lower(email) = lower($1)")
        .bind(email)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?
        .ok_or_else(|| AdminError("aucun compte pour cet e-mail".into()))?;
    let mut removed = [0_u64; 4];
    for (slot, sql) in [
        "DELETE FROM user_totp WHERE user_id = $1",
        "DELETE FROM webauthn_credentials WHERE user_id = $1",
        "DELETE FROM recovery_codes WHERE user_id = $1",
        "DELETE FROM sessions WHERE user_id = $1",
    ]
    .into_iter()
    .enumerate()
    {
        removed[slot] = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(database)?
            .rows_affected();
    }
    crate::auth::rate_limit::clear_mfa(&mut tx, id)
        .await
        .map_err(database)?;
    let report = MfaReset {
        totp: removed[0],
        passkeys: removed[1],
        recovery_codes: removed[2],
        sessions_revoked: removed[3],
    };
    audit(
        &mut tx,
        None,
        "auth.mfa.reset.cli",
        json!({
            "user_id": id,
            "totp": report.totp,
            "passkeys": report.passkeys,
            "recovery_codes": report.recovery_codes,
            "sessions_revoked": report.sessions_revoked,
        }),
    )
    .await
    .map_err(database)?;
    tx.commit().await.map_err(database)?;
    Ok(report)
}

/// Webhook de la GitHub App au retrait du domaine du panneau.
#[derive(Debug, PartialEq, Eq)]
pub enum WebhookMove {
    /// Rien a deplacer (domaine non confirme ou pas d'App).
    Unchanged,
    /// Webhook ramene sur cette URL.
    Moved(String),
    /// Echec : a corriger a la main sur GitHub, vers cette URL (si connue).
    Failed(Option<String>),
}

/// Issue de `reset-panel-domain`.
#[derive(Debug)]
pub struct PanelReset {
    /// Hote retire, ou `None` s'il n'y en avait pas.
    pub removed: Option<String>,
    pub github: WebhookMove,
}

/// Retire le domaine du panneau (audite). Domaine confirme : le webhook de
/// la GitHub App revient d'abord sur l'acces direct. Commande de secours :
/// sans cle (`age.key`) ni client GitHub (`None`), ou si GitHub refuse, le
/// domaine est retire quand meme et `github` dit quoi corriger a la main.
pub async fn reset_panel_domain(
    db: &PgPool,
    cfg: &Config,
    secrets: Option<&SecretBox>,
    client: Option<&GithubClient>,
) -> Result<PanelReset, AdminError> {
    let confirmed: Option<bool> =
        sqlx::query_scalar("SELECT panel_confirmed_at IS NOT NULL FROM domains WHERE panel")
            .fetch_optional(db)
            .await
            .map_err(database)?;
    let origin = github::direct_origin(cfg);
    let github = match (confirmed, &origin) {
        (Some(true), Some(origin)) => match (secrets, client) {
            (Some(secrets), Some(client)) => match github::move_webhook(
                db,
                cfg,
                secrets,
                client,
                Clock::system().unix_secs() as i64,
                origin,
            )
            .await
            {
                Ok(Some(url)) => WebhookMove::Moved(url),
                Ok(None) => WebhookMove::Unchanged,
                Err(_) => WebhookMove::Failed(Some(format!("{origin}/v1/webhooks/github"))),
            },
            // Cle ou client indisponible : App presente, webhook a deplacer
            // a la main.
            _ => match github::load(db).await.map_err(database)? {
                Some(_) => WebhookMove::Failed(Some(format!("{origin}/v1/webhooks/github"))),
                None => WebhookMove::Unchanged,
            },
        },
        (Some(true), None) => match github::load(db).await.map_err(database)? {
            Some(_) => WebhookMove::Failed(None),
            None => WebhookMove::Unchanged,
        },
        _ => WebhookMove::Unchanged,
    };
    let moved = matches!(github, WebhookMove::Moved(_));
    let remove = async {
        let mut tx = db.begin().await?;
        let removed = panel::remove(&mut tx).await?;
        if let Some(host) = &removed {
            panel::audit(
                &mut tx,
                None,
                "panel_domain.reset.cli",
                json!({ "domain": host, "github_webhook_moved": moved }),
            )
            .await?;
        }
        tx.commit().await?;
        Ok::<_, sqlx::Error>(removed)
    };
    match remove.await {
        Ok(removed) => Ok(PanelReset { removed, github }),
        // Webhook deja ramene sur 8443 mais domaine toujours actif : le dire.
        Err(e) if moved => Err(AdminError(format!(
            "base de donnees : {e} ; attention : le webhook de la GitHub App pointe deja sur l'acces direct alors que le domaine du panneau est toujours actif : relancez la commande"
        ))),
        Err(e) => Err(database(e)),
    }
}

/// Vide la liste d'IP autorisees (auditee). Renvoie le nombre d'entrees
/// retirees.
pub async fn clear_ip_allowlist(db: &PgPool) -> Result<u64, AdminError> {
    let mut tx = db.begin().await.map_err(database)?;
    let entries: Option<i32> =
        sqlx::query_scalar("SELECT cardinality(ip_allowlist) FROM instance LIMIT 1 FOR UPDATE")
            .fetch_optional(&mut *tx)
            .await
            .map_err(database)?;
    let entries = u64::try_from(entries.unwrap_or(0)).unwrap_or(0);
    if entries > 0 {
        sqlx::query("UPDATE instance SET ip_allowlist = '{}'")
            .execute(&mut *tx)
            .await
            .map_err(database)?;
        sqlx::query(
            "INSERT INTO audit_events (id, actor_id, action, target, detail) \
             VALUES ($1, NULL, 'settings.security.ip_allowlist.clear.cli', 'settings', $2)",
        )
        .bind(uuid::Uuid::new_v4())
        .bind(json!({ "entries": entries }))
        .execute(&mut *tx)
        .await
        .map_err(database)?;
    }
    tx.commit().await.map_err(database)?;
    Ok(entries)
}

/// Nouveau jeton de l'assistant d'installation (24 heures), tant qu'aucun
/// compte n'existe ; le precedent cesse aussitot d'etre valable. Le fichier
/// est donne a `owner` (uid, gid du compte du service) s'il est fourni.
/// Audite, sans le jeton.
///
/// Si un compte existe (avant, ou cree pendant l'ecriture), le fichier
/// `setup_token` restant est supprime : il ne vaut plus rien (l'assistant
/// verifie les comptes d'abord), et le service, qui ne peut pas toujours
/// ecrire dans son dossier de configuration, a pu le laisser.
pub async fn setup_token(
    db: &PgPool,
    config_dir: &Path,
    owner: Option<(u32, u32)>,
) -> Result<Zeroizing<String>, AdminError> {
    let closed = || {
        AdminError(
            "un compte existe deja : l'assistant d'installation est ferme (connexion ou reset-password)"
                .into(),
        )
    };
    if has_accounts(db).await? {
        remove_stale_setup_token(config_dir)?;
        return Err(closed());
    }
    let token = setup_token::replace(config_dir, owner, setup_token::unix_now())
        .map_err(|e| AdminError(format!("ecriture du jeton : {e}")))?;
    // Assistant termine pendant l'ecriture : ce jeton neuf est deja mort.
    if has_accounts(db).await? {
        remove_stale_setup_token(config_dir)?;
        return Err(closed());
    }
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail)          VALUES ($1, NULL, 'setup.token.cli', 'instance', '{}'::jsonb)",
    )
    .bind(uuid::Uuid::new_v4())
    .execute(db)
    .await
    .map_err(database)?;
    Ok(token)
}

async fn has_accounts(db: &PgPool) -> Result<bool, AdminError> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users)")
        .fetch_one(db)
        .await
        .map_err(database)
}

/// Supprime `<config_dir>/setup_token` s'il existe.
fn remove_stale_setup_token(config_dir: &Path) -> Result<(), AdminError> {
    match std::fs::remove_file(config_dir.join(setup_token::FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(AdminError(format!(
            "suppression de l'ancien jeton d'installation : {e}"
        ))),
        _ => Ok(()),
    }
}

/// Issue de `revoke-agent`.
#[derive(Debug, PartialEq, Eq)]
pub enum AgentRevoke {
    /// `revoked_at` pose maintenant.
    Revoked,
    /// Deja revoque : date d'origine conservee.
    AlreadyRevoked,
}

/// Revoque le serveur `id` par la fonction commune au panneau
/// (`agents::servers::revoke`, audit `server.revoke.cli` sans acteur) :
/// `revoked_at` pose s'il ne l'etait pas, ligne gardee. Ce processus n'a pas
/// le registre des agents : le service ferme la connexion en quelques
/// secondes et refuse ses reconnexions (`agents::transport`). Le serveur
/// local est refuse.
pub async fn revoke_agent(db: &PgPool, id: ServerId) -> Result<AgentRevoke, AdminError> {
    match servers::revoke(db, None, id, None, "server.revoke.cli").await {
        Ok(Revocation::Revoked) => Ok(AgentRevoke::Revoked),
        Ok(Revocation::AlreadyRevoked) => Ok(AgentRevoke::AlreadyRevoked),
        Err(ManageError::NotFound) => Err(AdminError(format!("aucun serveur {id}"))),
        Err(ManageError::Db(e)) => Err(database(e)),
        Err(e) => Err(AdminError(e.to_string())),
    }
}

/// Jeton de jonction cree par `create-join-token`. `Debug` ne montre pas
/// la chaine.
pub struct CliJoinToken {
    /// Chaine `cj1_...` a passer a `install.sh --join` (contient le jeton).
    pub join: Zeroizing<String>,
    pub server_id: ServerId,
    /// Echeance, RFC 3339 (UTC).
    pub expires_at: String,
}

impl fmt::Debug for CliJoinToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CliJoinToken")
            .field("join", &"<masquee>")
            .field("server_id", &self.server_id)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Cree un jeton de jonction pour le serveur `raw_name`, comme la route
/// `POST /api/servers/join-tokens` (nom, lien et IP annoncee, epingle du
/// panneau, puis sous verrou : purge, nom libre, plafond, insertion,
/// audit), sans compte ni confirmation : la commande est reservee a root
/// sur la machine du plan de controle. `cfg` : configuration du service,
/// IP publique comprise.
pub async fn create_join_token(
    db: &PgPool,
    cfg: &Config,
    raw_name: &str,
) -> Result<CliJoinToken, AdminError> {
    let name =
        enroll::clean_server_name(raw_name).map_err(|e| AdminError(e.explanation().into()))?;
    let public_ip = enroll::check_link(cfg).map_err(|r| AdminError(r.explanation().into()))?;
    // Comme la route : sans cle des ordres lisible par le service, le noeud
    // ne recevrait pas sa cle publique (l'enrolement repondrait d'ailleurs
    // 503 sans consommer le jeton).
    if let Err(e) = OpSigner::check_key(&cfg.config_dir) {
        return Err(AdminError(format!(
            "{OPS_SIGNER_UNAVAILABLE} (ops_signer_unavailable : {} : {e})",
            cfg.config_dir.join(OPS_KEY_FILE).display()
        )));
    }
    let pin = enroll::panel_pin(&cfg.config_dir)
        .map_err(|e| AdminError(format!("certificat du panneau : {e}")))?;
    let mut tx = db.begin().await.map_err(database)?;
    enroll::lock(&mut tx).await.map_err(database)?;
    enroll::purge(&mut tx).await.map_err(database)?;
    if let Some(refusal) = enroll::creation_refusal(&mut tx, &name)
        .await
        .map_err(database)?
    {
        return Err(AdminError(refusal.explanation().into()));
    }
    let token =
        enroll::generate().map_err(|e| AdminError(format!("generateur aleatoire : {e}")))?;
    let created = enroll::insert(&mut tx, &name, &token, None)
        .await
        .map_err(database)?;
    enroll::audit_creation(
        &mut tx,
        None,
        "server.join_token.create.cli",
        &name,
        &created,
    )
    .await
    .map_err(database)?;
    tx.commit().await.map_err(database)?;
    let join = Zeroizing::new(enroll::join_string(
        &enroll::panel_url(public_ip, cfg.panel_port),
        &pin,
        &token,
    ));
    Ok(CliJoinToken {
        join,
        server_id: created.server_id,
        expires_at: created.expires_at,
    })
}

/// Serveur liste par `list-servers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRow {
    pub id: uuid::Uuid,
    pub name: String,
    /// `local` ou `remote`.
    pub kind: String,
    /// `control` ou `node`.
    pub role: String,
    pub revoked: bool,
    /// Adresse distante de la derniere connexion au lien.
    pub address: Option<String>,
    /// Version de l'agent (informations du noeud, donnee de l'agent).
    pub agent_version: Option<String>,
    /// Derniere connexion ou deconnexion observee, RFC 3339 (UTC).
    pub last_seen_at: Option<String>,
}

/// Serveurs : local d'abord, puis par date d'ajout.
pub async fn list_servers(db: &PgPool) -> Result<Vec<ServerRow>, AdminError> {
    type Row = (
        uuid::Uuid,
        String,
        String,
        String,
        bool,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, name, kind, role, revoked_at IS NOT NULL, address, agent_version, \
                to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
         FROM servers ORDER BY kind = 'local' DESC, created_at, name, id",
    )
    .fetch_all(db)
    .await
    .map_err(database)?;
    Ok(rows
        .into_iter()
        .map(
            |(id, name, kind, role, revoked, address, agent_version, last_seen_at)| ServerRow {
                id,
                name,
                kind,
                role,
                revoked,
                address,
                agent_version,
                last_seen_at,
            },
        )
        .collect())
}

/// Tableau de `list-servers` : une ligne d'en-tete puis une ligne par
/// serveur, colonnes separees par des tabulations (`ID NOM TYPE ROLE ETAT
/// ADRESSE AGENT DERNIER_CONTACT`). ETAT : `revoque`, `en_attente` (jamais
/// connecte au lien) ou `vu` (connecte au moins une fois). Champ vide :
/// `-` ; caracteres de controle et espaces d'un champ (donnees de l'agent
/// comprises) remplaces par `?`, pour qu'une valeur ne casse ni une ligne
/// ni une colonne.
pub fn render_servers(rows: &[ServerRow]) -> String {
    fn cell(value: Option<&str>) -> String {
        match value {
            None | Some("") => "-".into(),
            Some(v) => v
                .chars()
                .map(|c| {
                    if c.is_control() || c.is_whitespace() {
                        '?'
                    } else {
                        c
                    }
                })
                .collect(),
        }
    }
    let mut out = String::from("ID\tNOM\tTYPE\tROLE\tETAT\tADRESSE\tAGENT\tDERNIER_CONTACT\n");
    for r in rows {
        let state = if r.revoked {
            "revoque"
        } else if r.address.is_none() {
            "en_attente"
        } else {
            "vu"
        };
        let id = r.id.to_string();
        let fields = [
            cell(Some(&id)),
            cell(Some(&r.name)),
            cell(Some(&r.kind)),
            cell(Some(&r.role)),
            state.to_string(),
            cell(r.address.as_deref()),
            cell(r.agent_version.as_deref()),
            cell(r.last_seen_at.as_deref()),
        ];
        out.push_str(&fields.join("\t"));
        out.push('\n');
    }
    out
}
