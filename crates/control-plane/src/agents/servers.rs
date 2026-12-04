//! Table `servers` : agents autorises a se connecter (empreinte de leur
//! certificat client), et enregistrement du serveur local.

use std::fmt;
use std::net::IpAddr;
use std::path::Path;

use proto::NodeInfo;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use shared::ids::ServerId;
use sqlx::PgPool;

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
fn clean(text: &str) -> Option<String> {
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
