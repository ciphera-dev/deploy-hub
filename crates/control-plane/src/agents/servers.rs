//! Table `servers` : agents autorises a se connecter (empreinte de leur
//! certificat client), enregistrement du serveur local, et gestion d'un
//! serveur (renommage, drainage, IP publiques, revocation), commune au
//! panneau et a `ciphera admin`.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

use proto::NodeInfo;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use serde_json::json;
use shared::config::Config;
use shared::ids::ServerId;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::agents::enroll;
use crate::agents::registry::AgentRegistry;

/// Serveur verrouille (`FOR UPDATE`) pour une modification.
#[derive(sqlx::FromRow)]
struct Locked {
    name: String,
    local: bool,
    revoked: bool,
    draining: bool,
}

async fn lock_server(conn: &mut PgConnection, id: ServerId) -> sqlx::Result<Option<Locked>> {
    sqlx::query_as(
        "SELECT name, kind = 'local' AS local, revoked_at IS NOT NULL AS revoked, \
                draining_at IS NOT NULL AS draining \
         FROM servers WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(conn)
    .await
}

async fn audit(
    conn: &mut PgConnection,
    actor: Option<Uuid>,
    action: &str,
    detail: serde_json::Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO audit_events (id, actor_id, action, target, detail) \
         VALUES ($1, $2, $3, 'server', $4)",
    )
    .bind(Uuid::new_v4())
    .bind(actor)
    .bind(action)
    .bind(detail)
    .execute(conn)
    .await?;
    Ok(())
}

/// Modification ou revocation d'un serveur refusee.
#[derive(Debug)]
pub enum ManageError {
    NotFound,
    /// Le serveur local (plan de controle) ne se revoque, ne se renomme ni
    /// ne se draine.
    LocalServer,
    /// Serveur revoque : plus modifiable.
    Revoked,
    /// Nom pris par un serveur distant actif ou un jeton encore utilisable.
    NameTaken,
    /// Revocation refusee : environnements places sur le serveur ou qui le
    /// quittent (`projet/environnement`, par projet puis par nom).
    HasEnvironments(Vec<String>),
    /// Revocation refusee : bases managees placees sur le serveur (noms, par
    /// nom ; D10).
    HasDatabases(Vec<String>),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for ManageError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

impl fmt::Display for ManageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("serveur introuvable"),
            Self::LocalServer => f.write_str(
                "le serveur local (plan de controle) ne se revoque, ne se renomme ni ne se draine",
            ),
            Self::Revoked => f.write_str("serveur revoque"),
            Self::NameTaken => f.write_str("nom deja pris"),
            Self::HasEnvironments(names) => write!(
                f,
                "le serveur heberge encore des environnements ({}) : deplacez-les ou \
                 supprimez-les avant de le revoquer",
                names.join(", ")
            ),
            Self::HasDatabases(names) => write!(
                f,
                "le serveur porte encore des bases de donnees ({}) : supprimez-les avant de \
                 le revoquer",
                names.join(", ")
            ),
            Self::Db(e) => write!(f, "base de donnees : {e}"),
        }
    }
}

impl std::error::Error for ManageError {}

/// Issue d'une revocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revocation {
    /// `revoked_at` pose maintenant.
    Revoked,
    /// Deja revoque : date d'origine conservee, rien d'audite.
    AlreadyRevoked,
}

/// Revoque le serveur `id` : la seule fonction de revocation, pour le
/// panneau (`action` = `server.revoke`, `actor` = compte) et pour `ciphera
/// admin revoke-agent` (`server.revoke.cli`, sans acteur).
///
/// Dans une transaction, sous le verrou de la ligne : `revoked_at` pose,
/// audit (identifiant et nom), la ligne est gardee (historique, metriques,
/// nom libere pour un nouveau serveur). Puis, apres validation, la connexion
/// de l'agent est fermee tout de suite par `registry` (le service) ; sans
/// registre (`ciphera admin`, autre processus), le service la ferme en
/// quelques secondes (`transport::watch_revocations`). Dans les deux cas,
/// le lien refuse ensuite l'agent a l'authentification
/// ([`is_authorized`] exige `revoked_at IS NULL`, relu apres l'inscription),
/// bien que son certificat reste valide. Le serveur local est refuse
/// ([`ManageError::LocalServer`]), de meme qu'un serveur ou un
/// environnement est place ou qu'un environnement quitte
/// ([`ManageError::HasEnvironments`] : un serveur revoque ne peut plus etre
/// vide). Les retraits d'environnement qu'il n'a pas confirmes sont
/// abandonnes (il ne se reconnecte jamais).
pub async fn revoke(
    db: &PgPool,
    registry: Option<&AgentRegistry>,
    id: ServerId,
    actor: Option<Uuid>,
    action: &str,
) -> Result<Revocation, ManageError> {
    let mut tx = db.begin().await?;
    let server = lock_server(&mut tx, id)
        .await?
        .ok_or(ManageError::NotFound)?;
    if server.local {
        return Err(ManageError::LocalServer);
    }
    if server.revoked {
        return Ok(Revocation::AlreadyRevoked);
    }
    // Sous le verrou de la ligne : un deplacement vers ce serveur
    // (`environments::check_placeable`, `FOR SHARE`) attend ou a deja ete
    // vu ici.
    let hosted = hosted_names(&mut tx, id).await?;
    if !hosted.is_empty() {
        return Err(ManageError::HasEnvironments(hosted));
    }
    // Sous le meme verrou : une creation de base (`check_placeable`, `FOR
    // SHARE`) attend ou a deja ete vue ici.
    let databases = crate::domain::databases::ops::names_on(&mut tx, id.0).await?;
    if !databases.is_empty() {
        return Err(ManageError::HasDatabases(databases));
    }
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM environment_removals WHERE server_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        actor,
        action,
        json!({ "server_id": id, "name": server.name }),
    )
    .await?;
    tx.commit().await?;
    // Apres la validation (voir `AgentRegistry::disconnect`).
    if let Some(registry) = registry {
        registry.disconnect(id);
    }
    tracing::warn!(server_id = %id, "serveur revoque");
    Ok(Revocation::Revoked)
}

/// Environnements places sur `id` ou qui le quittent, en
/// `projet/environnement`.
pub async fn hosted_names(conn: &mut PgConnection, id: ServerId) -> sqlx::Result<Vec<String>> {
    Ok(crate::domain::environments::hosted(conn, id.0)
        .await?
        .into_iter()
        .map(|h| format!("{}/{}", h.project, h.environment))
        .collect())
}

/// Modification d'un serveur distant : nouveau nom (deja passe par
/// `enroll::clean_server_name`), drainage, IP publiques (deja verifiees
/// publiques par l'appelant ; `Some(None)` efface).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changes {
    pub name: Option<String>,
    pub draining: Option<bool>,
    pub public_ipv4: Option<Option<Ipv4Addr>>,
    pub public_ipv6: Option<Option<Ipv6Addr>>,
}

/// Renomme et/ou draine le serveur distant `id`, et/ou change ses IP
/// publiques, dans une transaction, sous le verrou des jetons de jonction
/// (`enroll::lock`, le meme que la creation d'un jeton : un nom ne peut pas
/// etre pris par les deux a la fois) puis de la ligne. Nom : unique parmi
/// les serveurs distants non revoques et les jetons encore utilisables
/// (`enroll::name_taken`, casse ignoree ; le serveur peut changer la casse
/// de son propre nom). Audit `server.rename` (ancien et nouveau nom),
/// `server.drain`, `server.undrain`, `server.public_ip` (anciennes et
/// nouvelles adresses), seulement pour ce qui change. Serveur local ou
/// revoque : refuse.
///
/// IP changees : notees fixees par un administrateur (l'enrolement ne les
/// propose plus) et domaine genere recree pour chaque environnement place
/// sur le serveur hors deplacement (`domains::regenerate_environment`), si
/// son hote change. Le changement d'IP est confirme par step-up dans la route
/// (`http::servers::update`, R25), mais il peut se repeter : la premiere
/// emission reste reportee (revue P13a, I2), et un hote inchange (seule
/// l'IPv6 changee) garde son certificat.
/// Rend les hotes supprimes, dont les certificats sont a retirer apres la
/// validation (`domains::remove_certificates`, puis `push_routes`).
pub async fn update(
    db: &PgPool,
    cfg: &Config,
    id: ServerId,
    actor: Uuid,
    changes: &Changes,
) -> Result<Vec<String>, ManageError> {
    let mut tx = db.begin().await?;
    enroll::lock(&mut tx).await?;
    let server = lock_server(&mut tx, id)
        .await?
        .ok_or(ManageError::NotFound)?;
    if server.local {
        return Err(ManageError::LocalServer);
    }
    if server.revoked {
        return Err(ManageError::Revoked);
    }
    if let Some(name) = changes.name.as_deref().filter(|n| *n != server.name) {
        if !name.eq_ignore_ascii_case(&server.name) && enroll::name_taken(&mut tx, name).await? {
            return Err(ManageError::NameTaken);
        }
        let renamed = sqlx::query("UPDATE servers SET name = $2 WHERE id = $1")
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await;
        match renamed {
            Ok(_) => {}
            // Filet : l'index unique des noms actifs.
            Err(e)
                if e.as_database_error().and_then(|d| d.constraint())
                    == Some("servers_active_remote_name") =>
            {
                return Err(ManageError::NameTaken);
            }
            Err(e) => return Err(e.into()),
        }
        audit(
            &mut tx,
            Some(actor),
            "server.rename",
            json!({ "server_id": id, "from": server.name, "to": name }),
        )
        .await?;
    }
    if let Some(draining) = changes.draining.filter(|d| *d != server.draining) {
        sqlx::query(
            "UPDATE servers SET draining_at = CASE WHEN $2 THEN now() ELSE NULL END WHERE id = $1",
        )
        .bind(id)
        .bind(draining)
        .execute(&mut *tx)
        .await?;
        let action = if draining {
            "server.drain"
        } else {
            "server.undrain"
        };
        audit(&mut tx, Some(actor), action, json!({ "server_id": id })).await?;
    }
    let mut removed_hosts = Vec::new();
    if changes.public_ipv4.is_some() || changes.public_ipv6.is_some() {
        let (v4, v6) = public_ips(&mut tx, id.0).await?;
        let new_v4 = changes.public_ipv4.unwrap_or(v4);
        let new_v6 = changes.public_ipv6.unwrap_or(v6);
        if (new_v4, new_v6) != (v4, v6) {
            sqlx::query(
                "UPDATE servers SET public_ipv4 = $2::inet, public_ipv6 = $3::inet, \
                 public_ip_edited_at = now() WHERE id = $1",
            )
            .bind(id)
            .bind(new_v4.map(|ip| ip.to_string()))
            .bind(new_v6.map(|ip| ip.to_string()))
            .execute(&mut *tx)
            .await?;
            audit(
                &mut tx,
                Some(actor),
                "server.public_ip",
                json!({
                    "server_id": id,
                    "public_ipv4": new_v4,
                    "public_ipv6": new_v6,
                    "previous_public_ipv4": v4,
                    "previous_public_ipv6": v6,
                }),
            )
            .await?;
            // Environnements servis par ce seul serveur ; un deplacement en
            // cours garde le domaine de l'ancien serveur jusqu'a sa fin, qui
            // le recree.
            let environments: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM environments WHERE server_id = $1 AND moving_from IS NULL \
                 ORDER BY created_at, id",
            )
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
            for environment in environments {
                removed_hosts.extend(
                    crate::domain::domains::regenerate_environment(
                        &mut tx,
                        cfg,
                        environment,
                        false,
                    )
                    .await?,
                );
            }
        }
    }
    tx.commit().await?;
    Ok(removed_hosts)
}

/// Copie publique du certificat de l'agent local, ecrite par `ciphera init`
/// (relative au dossier de configuration).
pub const LOCAL_AGENT_CERT: &str = "agents/local.crt";

#[derive(Debug)]
pub enum RegisterError {
    /// Certificat illisible ou sans SAN d'agent.
    BadCert,
    Db(sqlx::Error),
}

impl fmt::Display for RegisterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadCert => f.write_str("certificat d'agent illisible ou sans identifiant"),
            Self::Db(_) => f.write_str("base de donnees indisponible"),
        }
    }
}

impl std::error::Error for RegisterError {}

/// Vrai si `id` est enregistre avec cette empreinte (actuelle, ou celle du
/// certificat renouvele pas encore presente) et n'est pas revoque.
pub async fn is_authorized(
    db: &PgPool,
    id: ServerId,
    fingerprint: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM servers \
         WHERE id = $1 AND (cert_fingerprint = $2 OR next_cert_fingerprint = $2) \
         AND revoked_at IS NULL)",
    )
    .bind(id)
    .bind(fingerprint)
    .fetch_one(db)
    .await
}

/// Note le certificat renouvele de `id` (accepte en plus de l'actuel),
/// seulement si `current` est l'actuel et que le serveur n'est pas
/// revoque. Vrai si la ligne a change.
pub async fn set_next_cert(
    db: &PgPool,
    id: ServerId,
    current: &str,
    next: &str,
) -> Result<bool, sqlx::Error> {
    let n = sqlx::query(
        "UPDATE servers SET next_cert_fingerprint = $3 \
         WHERE id = $1 AND cert_fingerprint = $2 AND revoked_at IS NULL",
    )
    .bind(id)
    .bind(current)
    .bind(next)
    .execute(db)
    .await?
    .rows_affected();
    Ok(n == 1)
}

/// Premiere connexion avec le certificat renouvele : il remplace l'ancien
/// en une instruction (l'ancien n'est plus accepte). Vrai si remplace.
pub async fn promote_next_cert(
    db: &PgPool,
    id: ServerId,
    fingerprint: &str,
) -> Result<bool, sqlx::Error> {
    let n = sqlx::query(
        "UPDATE servers SET cert_fingerprint = next_cert_fingerprint, \
         next_cert_fingerprint = NULL \
         WHERE id = $1 AND next_cert_fingerprint = $2 AND revoked_at IS NULL",
    )
    .bind(id)
    .bind(fingerprint)
    .execute(db)
    .await?
    .rows_affected();
    Ok(n == 1)
}

/// Note la CA emettrice (`issuer` : SHA-256 de son certificat DER) du
/// certificat presente par `id`, s'il est toujours son certificat actuel.
pub async fn set_issuer(
    db: &PgPool,
    id: ServerId,
    fingerprint: &str,
    issuer: &[u8],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE servers SET cert_issuer_fingerprint = $3 \
         WHERE id = $1 AND cert_fingerprint = $2 AND revoked_at IS NULL \
         AND cert_issuer_fingerprint IS DISTINCT FROM $3",
    )
    .bind(id)
    .bind(fingerprint)
    .bind(issuer)
    .execute(db)
    .await?;
    Ok(())
}

/// Connexion acceptee de `id` : adresse distante (forme canonique : une
/// adresse IPv4 recue en `::ffff:a.b.c.d` sur un lien ecoutant sur `::` est
/// notee `a.b.c.d`), version du protocole negociee et `last_seen_at`. Les
/// colonnes de `NodeInfo` (`hostname`, `os`, `kernel`, `arch`,
/// `agent_version`) sont remises a `NULL` : celles d'une connexion
/// precedente ne decrivent plus l'agent, et un agent v7 les remplit aussitot
/// par `NodeInfo` (un agent v6 ne les remplit jamais, elles restent `NULL`).
pub async fn record_connection(
    db: &PgPool,
    id: ServerId,
    address: IpAddr,
    proto_version: u16,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE servers SET address = $2, proto_version = $3, last_seen_at = now(), \
         hostname = NULL, os = NULL, kernel = NULL, arch = NULL, agent_version = NULL \
         WHERE id = $1",
    )
    .bind(id)
    .bind(address.to_canonical().to_string())
    .bind(i32::from(proto_version))
    .execute(db)
    .await?;
    Ok(())
}

/// IP publiques du serveur `server` (adresses que le DNS de ses domaines
/// doit viser) ; `(None, None)` pour un serveur inconnu.
pub async fn public_ips(
    conn: &mut PgConnection,
    server: Uuid,
) -> sqlx::Result<(Option<Ipv4Addr>, Option<Ipv6Addr>)> {
    let row: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT host(public_ipv4), host(public_ipv6) FROM servers WHERE id = $1")
            .bind(server)
            .fetch_optional(conn)
            .await?;
    let Some((v4, v6)) = row else {
        return Ok((None, None));
    };
    let bad = |e: std::net::AddrParseError| sqlx::Error::Decode(Box::new(e));
    Ok((
        v4.map(|a| a.parse::<Ipv4Addr>()).transpose().map_err(bad)?,
        v6.map(|a| a.parse::<Ipv6Addr>()).transpose().map_err(bad)?,
    ))
}

/// IP publiques du serveur local recopiees de la configuration
/// (`Config::node_ips`, `CIPHERA_PUBLIC_IP` et `CIPHERA_PUBLIC_IP6`) : au
/// demarrage, apres l'enregistrement du serveur local. Une adresse absente
/// de la configuration est effacee.
pub async fn sync_local_public_ips(db: &PgPool, cfg: &Config) -> sqlx::Result<()> {
    let (v4, v6) = cfg.node_ips();
    let v4 = v4.map(|ip| ip.to_canonical()).filter(IpAddr::is_ipv4);
    let v6 = v6.filter(IpAddr::is_ipv6);
    sqlx::query(
        "UPDATE servers SET public_ipv4 = $1::inet, public_ipv6 = $2::inet \
         WHERE kind = 'local' \
           AND (public_ipv4 IS DISTINCT FROM $1::inet OR public_ipv6 IS DISTINCT FROM $2::inet)",
    )
    .bind(v4.map(|ip| ip.to_string()))
    .bind(v6.map(|ip| ip.to_string()))
    .execute(db)
    .await?;
    Ok(())
}

/// Adresse vue sur le lien proposee comme IP publique d'un serveur :
/// unicast globale seulement (ni privee, ni CGNAT `100.64.0.0/10`, ni
/// boucle locale, lien local, multidiffusion, diffusion, plages reservees ;
/// en IPv6, `2000::/3` seulement, hors adresses de transition 6to4
/// `2002::/16` et Teredo `2001::/32`, qui ne designent pas l'hote, et hors
/// `2001:2::/48`, `2001:10::/28` et `2001:20::/28`). Une
/// IPv4 vue en `::ffff:a.b.c.d` est rendue sous sa forme IPv4. Derriere un
/// NAT, l'adresse du lien n'est pas celle que le DNS doit viser : un
/// administrateur la corrige. Meme regle pour une adresse saisie par un
/// administrateur (`ip_not_public` si elle n'est pas rendue telle quelle).
///
/// Precision P02 : les plages de documentation (`192.0.2.0/24`,
/// `198.51.100.0/24`, `203.0.113.0/24`, `2001:db8::/32`) restent admises :
/// elles ne sont jamais routees, un administrateur qui les saisit ne vise
/// rien de reel, et les essais et la documentation en ont besoin.
pub fn suggested_public_ip(observed: IpAddr) -> Option<IpAddr> {
    match observed.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            let reserved = v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                // 0.0.0.0/8, CGNAT 100.64.0.0/10, IETF 192.0.0.0/24,
                // bancs d'essai 198.18.0.0/15, reserve 240.0.0.0/4.
                || a == 0
                || (a == 100 && (b & 0xc0) == 64)
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b & 0xfe) == 18)
                || a >= 240;
            (!reserved).then_some(IpAddr::V4(v4))
        }
        IpAddr::V6(v6) => {
            let [a, b, c, ..] = v6.segments();
            let global = (a & 0xe000) == 0x2000;
            let six_to_four = a == 0x2002;
            let teredo = a == 0x2001 && b == 0;
            // Bancs d'essai 2001:2::/48, ORCHID 2001:10::/28 et ORCHIDv2
            // 2001:20::/28 (adresses speciales de l'IANA : jamais celle d'un
            // hote joignable, revue P08).
            let benchmarking = a == 0x2001 && b == 0x0002 && c == 0;
            let orchid = a == 0x2001 && (b & 0xfff0) == 0x0010;
            let orchid_v2 = a == 0x2001 && (b & 0xfff0) == 0x0020;
            let special = six_to_four || teredo || benchmarking || orchid || orchid_v2;
            (global && !special).then_some(IpAddr::V6(v6))
        }
    }
}

/// Fin de la connexion de `id` : `last_seen_at` mis a jour.
pub async fn record_disconnection(db: &PgPool, id: ServerId) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE servers SET last_seen_at = now() WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Informations du noeud envoyees par l'agent (`NodeInfo`, deja passe par
/// `validate`). Donnees non fiables, affichees par le panneau : caracteres
/// de controle et de format retires, champ vide stocke `NULL`. Le role
/// declare n'est pas enregistre : `servers.role` vient de l'enrolement, pas
/// de l'agent.
pub async fn record_node_info(
    db: &PgPool,
    id: ServerId,
    info: &NodeInfo,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE servers SET hostname = $2, os = $3, kernel = $4, arch = $5, \
         agent_version = $6 WHERE id = $1",
    )
    .bind(id)
    .bind(clean(&info.hostname))
    .bind(clean(&info.os))
    .bind(clean(&info.kernel))
    .bind(clean(&info.arch))
    .bind(clean(&info.agent_version))
    .execute(db)
    .await?;
    Ok(())
}

/// Champ de `NodeInfo` affichable : barriere de confiance cote plan de
/// controle. Retire les caracteres de controle (Cc) et les caracteres de
/// format ou separateurs invisibles ou bidirectionnels (Cf, Zl, Zp) — dont
/// U+202E, qui inverserait le sens de lecture dans le panneau — puis coupe
/// les espaces de bord ; `None` s'il ne reste rien. La longueur est deja
/// bornee par `validate`.
pub(crate) fn clean(text: &str) -> Option<String> {
    let out: String = text
        .chars()
        .filter(|c| !c.is_control() && !is_format_or_separator(*c))
        .collect();
    let out = out.trim();
    (!out.is_empty()).then(|| out.to_string())
}

/// Caractere de format Unicode (Cf) ou separateur de ligne/paragraphe
/// (Zl/Zp) : invisible ou bidirectionnel.
fn is_format_or_separator(c: char) -> bool {
    matches!(c,
        '\u{061C}'
        | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{2028}'
        | '\u{2029}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2069}'
        | '\u{FEFF}'
        | '\u{E0000}'..='\u{E007F}')
}

/// Enregistre le serveur local d'apres le certificat PEM de son agent.
/// Idempotent : une ligne existante (meme revoquee) n'est jamais modifiee.
pub async fn register_local(db: &PgPool, cert_pem: &str) -> Result<ServerId, RegisterError> {
    let der =
        CertificateDer::from_pem_slice(cert_pem.as_bytes()).map_err(|_| RegisterError::BadCert)?;
    let id = pki::agent_id_from_cert(&der).ok_or(RegisterError::BadCert)?;
    let fingerprint = pki::fingerprint_sha256(&der);
    let inserted = sqlx::query(
        "INSERT INTO servers (id, name, kind, cert_fingerprint) \
         VALUES ($1, 'local', 'local', $2) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(&fingerprint)
    .execute(db)
    .await
    .map_err(RegisterError::Db)?
    .rows_affected();
    if inserted == 0
        && !is_authorized(db, id, &fingerprint)
            .await
            .map_err(RegisterError::Db)?
    {
        tracing::warn!(
            "serveur local {id} : deja enregistre autrement (autre certificat, ou revoque) ; \
             la ligne existante est conservee"
        );
    }
    Ok(id)
}

/// Enregistre le serveur local depuis `<config_dir>/agents/local.crt`.
/// `Ok(None)` si le fichier n'existe pas (instance initialisee sans agent).
pub async fn register_local_from_dir(
    db: &PgPool,
    config_dir: &Path,
) -> Result<Option<ServerId>, RegisterError> {
    match std::fs::read_to_string(config_dir.join(LOCAL_AGENT_CERT)) {
        Ok(pem) => register_local(db, &pem).await.map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(RegisterError::BadCert),
    }
}
