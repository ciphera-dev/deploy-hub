//! Signataire de certificats root (`ciphera admin sign-requests`,
//! agents::signer) et demandes du plan de controle (agents::certs::Renewals) :
//! le service ecrit une demande, le signataire ne signe que pour un serveur
//! enregistre et non revoque, et seulement pour la meme cle publique.
//! PostgreSQL requis (voir `common::database`).

mod common;

use std::path::Path;

use control_plane::agents::certs::{self, Renewals};
use control_plane::agents::signer::{self, CertRequest, Usage};
use control_plane::agents::{servers, transport};
use pki::Ca;
use shared::ids::ServerId;

/// Dossier de configuration du service apres `ciphera init` : certificat de
/// la CA, lien, panneau ; la cle de la CA n'y est posee que par
/// [`with_ca_key`] (cote root).
fn config_dir(ca: &Ca) -> common::TempDir {
    let tmp = common::TempDir::new();
    for sub in ["ca", "tls", "agents"] {
        std::fs::create_dir_all(tmp.0.join(sub)).unwrap();
    }
    std::fs::write(tmp.0.join("ca/ca.crt"), ca.cert_pem()).unwrap();
    for (crt, key) in certs::OWN_CERTS {
        let mut b = ca
            .issue_server_cert(&["203.0.113.7".into(), "localhost".into()])
            .unwrap();
        std::fs::write(tmp.0.join(crt), &b.cert_pem).unwrap();
        std::fs::write(tmp.0.join(key), b.key_pem.take().unwrap().as_bytes()).unwrap();
    }
    tmp
}

/// Cle de la CA posee comme par root : 0600, proprietaire du processus.
fn with_ca_key(dir: &Path, ca: &Ca) {
    let path = dir.join(certs::CA_KEY);
    std::fs::write(&path, ca.key_pem().as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn request_path(data: &Path, name: &str) -> std::path::PathBuf {
    data.join(signer::REQUESTS_DIR).join(format!("{name}.json"))
}

fn response_path(data: &Path, name: &str) -> std::path::PathBuf {
    data.join(signer::RESPONSES_DIR).join(format!("{name}.crt"))
}

async fn next_fingerprint(db: &sqlx::PgPool, id: ServerId) -> Option<String> {
    sqlx::query_scalar("SELECT next_cert_fingerprint FROM servers WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

/// Agent enregistre : la demande est signee pour la meme cle, l'empreinte
/// du nouveau certificat est notee en base, la reponse porte l'identifiant
/// de la demande et la demande est supprimee.
#[tokio::test]
async fn signer_signs_a_registered_agent_for_the_same_key() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    with_ca_key(&dir.0, &ca);
    let data = common::TempDir::new();
    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let cert = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    servers::register_local(&db, &cert.cert_pem).await.unwrap();
    let der = pki::der_from_pem(&cert.cert_pem).unwrap();
    let request = CertRequest::agent(id, &der).unwrap();
    signer::write_request(&data.0, &request).unwrap();
    assert!(signer::has_requests(&data.0).unwrap());

    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert_eq!(report.signed, vec![id.to_string()]);
    assert!(report.refused.is_empty(), "{:?}", report.refused);
    assert!(!request_path(&data.0, &id.to_string()).exists());
    assert!(!signer::has_requests(&data.0).unwrap());

    let (answered, pem) = signer::read_response(&data.0, &id.to_string())
        .unwrap()
        .unwrap();
    assert_eq!(answered, request.request_id);
    let new_der = pki::der_from_pem(&pem).unwrap();
    assert_eq!(pki::agent_id_from_cert(&new_der), Some(id));
    assert_eq!(pki::public_key_der(&new_der).unwrap(), key.public_key_der());
    assert!(pki::issued_by(
        &pki::der_from_pem(ca.cert_pem()).unwrap(),
        &new_der
    ));
    assert_eq!(
        next_fingerprint(&db, id).await,
        Some(pki::fingerprint_sha256(&new_der))
    );
}

/// Jamais de nouvelle cle publique : empreinte de cle differente du
/// certificat joint, certificat d'une autre cle (meme CA, meme identifiant,
/// empreinte non enregistree), certificat du lien d'une autre cle. Rien
/// n'est signe ni note, la demande est supprimee.
#[tokio::test]
async fn signer_refuses_new_public_key() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    with_ca_key(&dir.0, &ca);
    let data = common::TempDir::new();
    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let registered = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    servers::register_local(&db, &registered.cert_pem)
        .await
        .unwrap();
    let other_key = pki::AgentKey::generate().unwrap();
    let other = ca.issue_agent_cert(id, other_key.public_key_der()).unwrap();
    let other_der = pki::der_from_pem(&other.cert_pem).unwrap();

    // Empreinte de cle annoncee differente de celle du certificat joint.
    let mut mismatch =
        CertRequest::agent(id, &pki::der_from_pem(&registered.cert_pem).unwrap()).unwrap();
    mismatch.public_key_sha256 = signer::public_key_sha256(&other_der).unwrap();
    // Certificat d'une autre cle, coherent mais non enregistre.
    let new_key = CertRequest::agent(id, &other_der).unwrap();
    for request in [mismatch, new_key] {
        signer::write_request(&data.0, &request).unwrap();
        let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
        assert!(report.signed.is_empty());
        assert_eq!(report.refused.len(), 1, "{:?}", report.refused);
        assert!(!request_path(&data.0, &id.to_string()).exists());
        assert!(!response_path(&data.0, &id.to_string()).exists());
        assert_eq!(next_fingerprint(&db, id).await, None);
    }

    // Lien : cle annoncee autre que celle de `tls/link.crt`.
    let link_pem = std::fs::read_to_string(dir.0.join(transport::LINK_CRT)).unwrap();
    let mut link = CertRequest::own(Usage::Link, &link_pem).unwrap();
    link.public_key_sha256 = signer::public_key_sha256(&other_der).unwrap();
    signer::write_request(&data.0, &link).unwrap();
    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert!(report.signed.is_empty());
    assert_eq!(report.refused.len(), 1);
    assert!(!response_path(&data.0, "link").exists());
    assert!(!request_path(&data.0, "link").exists());
}

/// Serveur revoque : meme le certificat enregistre n'est pas re-signe.
#[tokio::test]
async fn signer_refuses_revoked_server() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    with_ca_key(&dir.0, &ca);
    let data = common::TempDir::new();
    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let cert = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    servers::register_local(&db, &cert.cert_pem).await.unwrap();
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    let request = CertRequest::agent(id, &pki::der_from_pem(&cert.cert_pem).unwrap()).unwrap();
    signer::write_request(&data.0, &request).unwrap();
    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert!(report.signed.is_empty());
    assert_eq!(report.refused.len(), 1);
    assert!(
        report.refused[0].1.contains("revoque"),
        "{:?}",
        report.refused
    );
    assert!(!request_path(&data.0, &id.to_string()).exists());
    assert!(!response_path(&data.0, &id.to_string()).exists());
    assert_eq!(next_fingerprint(&db, id).await, None);
}

/// Demande en lien symbolique (vers une demande valide) : refusee sans
/// suivre le lien ; le lien est retire, sa cible reste.
#[cfg(unix)]
#[tokio::test]
async fn signer_refuses_symlink_request() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    with_ca_key(&dir.0, &ca);
    let data = common::TempDir::new();
    let elsewhere = common::TempDir::new();
    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let cert = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    servers::register_local(&db, &cert.cert_pem).await.unwrap();
    let request = CertRequest::agent(id, &pki::der_from_pem(&cert.cert_pem).unwrap()).unwrap();
    signer::write_request(&elsewhere.0, &request).unwrap();
    let target = request_path(&elsewhere.0, &id.to_string());
    std::fs::create_dir_all(data.0.join(signer::REQUESTS_DIR)).unwrap();
    let link = request_path(&data.0, &id.to_string());
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert!(report.signed.is_empty());
    assert_eq!(report.refused.len(), 1, "{:?}", report.refused);
    assert!(std::fs::symlink_metadata(&link).is_err(), "lien retire");
    assert!(target.is_file(), "cible intacte");
    assert!(!response_path(&data.0, &id.to_string()).exists());
    assert_eq!(next_fingerprint(&db, id).await, None);

    // Dossier des demandes remplace par un lien : rien n'est lu.
    std::fs::remove_dir(data.0.join(signer::REQUESTS_DIR)).unwrap();
    std::os::unix::fs::symlink(
        elsewhere.0.join(signer::REQUESTS_DIR),
        data.0.join(signer::REQUESTS_DIR),
    )
    .unwrap();
    assert!(signer::sign_requests(&db, &dir.0, &data.0).await.is_err());
    assert!(target.is_file());
    assert_eq!(next_fingerprint(&db, id).await, None);
}

/// Toute autre forme est refusee et supprimee : champ inconnu, nom de
/// fichier different du contenu, usage du lien avec un serveur, JSON
/// illisible, fichier trop long.
#[tokio::test]
async fn signer_refuses_other_shapes() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    with_ca_key(&dir.0, &ca);
    let data = common::TempDir::new();
    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let cert = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    servers::register_local(&db, &cert.cert_pem).await.unwrap();
    let request = CertRequest::agent(id, &pki::der_from_pem(&cert.cert_pem).unwrap()).unwrap();
    let mut good = serde_json::to_value(&request).unwrap();
    let requests = data.0.join(signer::REQUESTS_DIR);
    std::fs::create_dir_all(&requests).unwrap();

    good["extra"] = serde_json::json!(1);
    std::fs::write(
        requests.join(format!("{id}.json")),
        serde_json::to_vec(&good).unwrap(),
    )
    .unwrap();
    good.as_object_mut().unwrap().remove("extra");
    std::fs::write(
        requests.join(format!("{}.json", ServerId::new())),
        serde_json::to_vec(&good).unwrap(),
    )
    .unwrap();
    good["usage"] = serde_json::json!("link");
    std::fs::write(
        requests.join("link.json"),
        serde_json::to_vec(&good).unwrap(),
    )
    .unwrap();
    std::fs::write(requests.join("panel.json"), b"pas du json").unwrap();
    std::fs::write(requests.join("other.json"), vec![b' '; 64 * 1024]).unwrap();

    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert!(report.signed.is_empty(), "{:?}", report.signed);
    assert_eq!(report.refused.len(), 5, "{:?}", report.refused);
    assert!(!signer::has_requests(&data.0).unwrap());
    assert_eq!(next_fingerprint(&db, id).await, None);
    let responses = data.0.join(signer::RESPONSES_DIR);
    assert!(
        !responses.exists() || std::fs::read_dir(&responses).unwrap().next().is_none(),
        "aucune reponse"
    );
}

/// Le plan de controle ne lit jamais `ca/ca.key` : l'unite la lui rend
/// inaccessible, le code du service ne la nomme pas, et ses
/// renouvellements (lien, panneau) passent par une demande au signataire
/// sur un dossier de configuration qui n'a pas cette cle.
#[tokio::test]
async fn control_plane_never_opens_ca_key() {
    // Configuration : cle masquee au service par systemd.
    let unit = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/systemd/ciphera.service"),
    )
    .unwrap();
    assert!(
        unit.lines()
            .map(str::trim)
            .any(|l| l == "InaccessiblePaths=-/etc/ciphera/ca/ca.key"),
        "ciphera.service doit masquer ca.key"
    );
    // Chemins : seuls le signataire, l'init (root), la rotation de la CA
    // (root) et `renew-certs` (root, agents::certs hors de `Renewals`)
    // nomment la cle de la CA.
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut checked = 0;
    for (path, text) in rust_sources(&src) {
        let rel = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let scope = match rel.as_str() {
            "agents/signer.rs" | "agents/rotation.rs" | "init.rs" => continue,
            "agents/certs.rs" => {
                let start = text.find("impl Renewals {").expect("impl Renewals");
                let len = text[start..].find("\n}\n").expect("fin de impl Renewals");
                text[start..start + len].to_string()
            }
            _ => text,
        };
        for forbidden in ["load_ca", "CA_KEY", "ca.key"] {
            assert!(!scope.contains(forbidden), "{rel} contient {forbidden}");
        }
        checked += 1;
    }
    assert!(checked > 20, "sources parcourues : {checked}");

    // Execution : renouvellement du lien et du panneau sans la cle.
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    let data = common::TempDir::new();
    let key_before = std::fs::read_to_string(dir.0.join(transport::LINK_KEY)).unwrap();
    let crt_before = std::fs::read_to_string(dir.0.join(transport::LINK_CRT)).unwrap();
    let renewals = Renewals::new(&dir.0, &data.0);
    assert!(renewals.request_own(certs::now_unix()).is_empty(), "pas du");
    let later = certs::now_unix() + 700 * 86_400;
    assert_eq!(
        renewals.request_own(later),
        vec![transport::LINK_CRT, certs::PANEL_CRT]
    );
    // Deja demandes : pas de doublon.
    assert!(renewals.request_own(later).is_empty());
    assert!(request_path(&data.0, "link").is_file());
    assert!(request_path(&data.0, "panel").is_file());
    assert!(!dir.0.join(certs::CA_KEY).exists());

    // Signataire (root) : la cle n'existe que le temps de signer.
    with_ca_key(&dir.0, &ca);
    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert_eq!(report.signed.len(), 2, "{:?}", report.refused);
    std::fs::remove_file(dir.0.join(certs::CA_KEY)).unwrap();

    assert_eq!(
        renewals.install_own_responses(certs::now_unix()),
        vec![transport::LINK_CRT, certs::PANEL_CRT]
    );
    let crt_after = std::fs::read_to_string(dir.0.join(transport::LINK_CRT)).unwrap();
    assert_ne!(crt_after, crt_before);
    assert_eq!(
        std::fs::read_to_string(dir.0.join(transport::LINK_KEY)).unwrap(),
        key_before,
        "meme cle"
    );
    transport::server_config(&transport::LinkTls::load(&dir.0).unwrap()).unwrap();
    // Reponse deja appliquee : rien de plus.
    assert!(renewals.install_own_responses(certs::now_unix()).is_empty());
}

// --- Enrolement : premier certificat d'un agent distant ---------------------

/// Etat du jeton de jonction insere par [`insert_token`].
struct Token {
    /// Serveur lie au jeton.
    server_id: ServerId,
    /// Jeton utilise (`used_at` pose).
    used: bool,
    /// Empreinte de la cle liee au jeton.
    spki_sha256: Option<String>,
    /// Echeance relative a maintenant, en secondes (negative : passee).
    expires_in: f64,
}

/// Ligne `join_tokens` comme l'ecrirait le service (taches 6 et 7) : le
/// jeton lui-meme n'est jamais connu du signataire, seul son identifiant.
async fn insert_token(db: &sqlx::PgPool, token: &Token) -> uuid::Uuid {
    let id = uuid::Uuid::new_v4();
    let hash = [
        uuid::Uuid::new_v4().into_bytes(),
        uuid::Uuid::new_v4().into_bytes(),
    ]
    .concat();
    sqlx::query(
        "INSERT INTO join_tokens \
           (id, token_hash, server_name, created_at, expires_at, used_at, spki_sha256, server_id) \
         VALUES ($1, $2, 'noeud-1', now() - interval '2 hours', \
                 now() + make_interval(secs => $3), \
                 CASE WHEN $4 THEN now() ELSE NULL END, $5, $6)",
    )
    .bind(id)
    .bind(hash)
    .bind(token.expires_in)
    .bind(token.used)
    .bind(token.spki_sha256.as_deref())
    .bind(token.server_id)
    .execute(db)
    .await
    .unwrap();
    id
}

/// Jeton : `issued_at` pose et certificat enregistre.
async fn token_issue(db: &sqlx::PgPool, token: uuid::Uuid) -> (bool, Option<String>) {
    sqlx::query_as("SELECT issued_at IS NOT NULL, cert_pem FROM join_tokens WHERE id = $1")
        .bind(token)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn server_exists(db: &sqlx::PgPool, id: ServerId) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM servers WHERE id = $1)")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

fn issued_log(data: &Path) -> String {
    std::fs::read_to_string(data.join(signer::ISSUED_LOG)).unwrap_or_default()
}

/// Registre root des enrolements (`ca/enrolled`).
fn registry(config: &Path) -> String {
    std::fs::read_to_string(config.join(signer::ENROLLED_REGISTRY)).unwrap_or_default()
}

/// Lignes `enroll` du registre pour `id`.
fn enrolled_lines(config: &Path, id: ServerId) -> usize {
    registry(config)
        .lines()
        .filter(|l| l.contains(" enroll ") && l.contains(&format!("server={id} ")))
        .count()
}

/// Lignes `local` du registre.
fn local_lines(config: &Path) -> Vec<String> {
    registry(config)
        .lines()
        .filter(|l| l.contains(" local "))
        .map(str::to_string)
        .collect()
}

/// Instance prete a signer, agent distant qui a genere sa cle et sa CSR,
/// jeton consomme par cette cle (etat laisse par la route d'enrolement).
/// Agent local comme apres `ciphera init` : son certificat dans son propre
/// dossier (`agent`, ailleurs `/etc/ciphera-agent`, compte de l'agent) et
/// sa copie `agents/local.crt` (au service).
struct Enroll {
    db: sqlx::PgPool,
    _guard: common::TestDb,
    ca: Ca,
    dir: common::TempDir,
    data: common::TempDir,
    agent: common::TempDir,
    local: ServerId,
    id: ServerId,
    key: pki::AgentKey,
    csr: String,
    token: uuid::Uuid,
}

impl Enroll {
    async fn new() -> Self {
        let (db, guard) = common::database().await;
        let ca = Ca::generate("instance").unwrap();
        let dir = config_dir(&ca);
        with_ca_key(&dir.0, &ca);
        let data = common::TempDir::new();
        let agent = common::TempDir::new();
        let local = ServerId::new();
        let local_key = pki::AgentKey::generate().unwrap();
        let local_cert = ca
            .issue_agent_cert(local, local_key.public_key_der())
            .unwrap();
        std::fs::write(agent.0.join(signer::AGENT_CERT), &local_cert.cert_pem).unwrap();
        std::fs::write(dir.0.join(servers::LOCAL_AGENT_CERT), &local_cert.cert_pem).unwrap();
        let id = ServerId::new();
        let key = pki::AgentKey::generate().unwrap();
        let csr = key.csr_pem().unwrap();
        let token = insert_token(
            &db,
            &Token {
                server_id: id,
                used: true,
                spki_sha256: Some(pki::fingerprint_sha256(key.public_key_der())),
                expires_in: 3000.0,
            },
        )
        .await;
        Self {
            db,
            _guard: guard,
            ca,
            dir,
            data,
            agent,
            local,
            id,
            key,
            csr,
            token,
        }
    }

    fn request(&self) -> CertRequest {
        CertRequest::enroll(self.id, self.token, &self.csr).unwrap()
    }

    /// Passage du signataire comme `ciphera admin sign-requests` : graine
    /// de l'agent local (echec : simple avertissement), puis demandes.
    async fn sign(&self, request: &CertRequest) -> signer::SignReport {
        signer::write_request(&self.data.0, request).unwrap();
        let _ = signer::seed_enrolled(&self.dir.0, &self.agent.0);
        signer::sign_requests(&self.db, &self.dir.0, &self.data.0)
            .await
            .unwrap()
    }

    /// Nouveau serveur distant : identifiant, cle et jeton consomme neufs.
    async fn another(&self) -> (ServerId, pki::AgentKey, uuid::Uuid) {
        let id = ServerId::new();
        let key = pki::AgentKey::generate().unwrap();
        let token = consumed_token(&self.db, id, &key).await;
        (id, key, token)
    }

    /// Refusee pour une raison qui contient `why` : ni reponse, ni
    /// certificat note, ni ligne au journal d'emission, demande retiree.
    async fn assert_refused(&self, request: &CertRequest, why: &str) {
        let report = self.sign(request).await;
        assert!(report.signed.is_empty(), "{report:?}");
        assert_eq!(report.refused.len(), 1, "{report:?}");
        assert!(
            report.refused[0].1.contains(why),
            "raison attendue {why:?} : {:?}",
            report.refused
        );
        assert!(!request_path(&self.data.0, &request.name()).exists());
        assert!(!response_path(&self.data.0, &self.id.to_string()).exists());
        assert_eq!(token_issue(&self.db, self.token).await, (false, None));
        assert!(issued_log(&self.data.0).is_empty());
        assert!(!server_exists(&self.db, self.id).await);
        assert_eq!(enrolled_lines(&self.dir.0, self.id), 0, "rien d'inscrit");
    }
}

/// Jeton consomme par la cle de la CSR : certificat d'agent emis pour
/// l'identifiant du jeton (SAN impose, usage client seul, cle de la CSR),
/// note dans le jeton avec la date d'emission, meme certificat dans la
/// reponse, une ligne au journal d'emission ; aucune ligne `servers`
/// (creee par le service a la releve, tache 7).
#[tokio::test]
async fn enroll_request_is_signed_for_a_consumed_token() {
    use x509_parser::extensions::GeneralName;
    use x509_parser::prelude::{FromDer, X509Certificate};

    let e = Enroll::new().await;
    let request = e.request();
    assert_eq!(request.name(), e.id.to_string());
    let report = e.sign(&request).await;
    assert_eq!(report.signed, vec![e.id.to_string()], "{report:?}");
    assert!(report.refused.is_empty());
    assert!(!signer::has_requests(&e.data.0).unwrap());

    let (answered, pem) = signer::read_response(&e.data.0, &e.id.to_string())
        .unwrap()
        .unwrap();
    assert_eq!(answered, request.request_id);
    let der = pki::der_from_pem(&pem).unwrap();
    assert_eq!(pki::agent_id_from_cert(&der), Some(e.id));
    assert_eq!(pki::public_key_der(&der).unwrap(), e.key.public_key_der());
    assert!(pki::issued_by(
        &pki::der_from_pem(e.ca.cert_pem()).unwrap(),
        &der
    ));
    let (_, cert) = X509Certificate::from_der(&der).unwrap();
    assert!(!cert.is_ca());
    let san = cert.subject_alternative_name().unwrap().unwrap();
    let expected = format!("urn:ciphera:agent:{}", e.id);
    assert_eq!(san.value.general_names.len(), 1, "ni DNS ni IP");
    assert!(
        matches!(san.value.general_names[0], GeneralName::URI(uri) if uri == expected),
        "SAN impose"
    );
    let eku = cert.extended_key_usage().unwrap().unwrap().value;
    assert!(eku.client_auth && !eku.server_auth && eku.other.is_empty());
    assert!(!eku.any && !eku.code_signing && !eku.email_protection);

    assert_eq!(token_issue(&e.db, e.token).await, (true, Some(pem.clone())));
    assert!(
        !server_exists(&e.db, e.id).await,
        "ligne creee par le service"
    );

    let log = issued_log(&e.data.0);
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 1, "{log}");
    let fields: Vec<&str> = lines[0].split(' ').collect();
    assert_eq!(fields.len(), 5, "{log}");
    assert!(fields[0].parse::<jiff::Timestamp>().is_ok(), "{log}");
    assert_eq!(fields[1], "enroll");
    assert_eq!(fields[2], format!("server={}", e.id));
    assert_eq!(fields[3], format!("cert={}", pki::fingerprint_sha256(&der)));
    assert_eq!(
        fields[4],
        format!("key={}", pki::fingerprint_sha256(e.key.public_key_der()))
    );
    assert!(!log.contains(&e.token.to_string()), "jamais le jeton");
    assert!(!log.contains("BEGIN"), "jamais la CSR ni le certificat");

    // Registre root : une ligne `enroll` pour cet identifiant et cette cle.
    let registry = registry(&e.dir.0);
    let lines: Vec<&str> = registry
        .lines()
        .filter(|l| !l.contains(" local "))
        .collect();
    assert_eq!(lines.len(), 1, "{registry}");
    let fields: Vec<&str> = lines[0].split(' ').collect();
    assert!(fields[0].parse::<jiff::Timestamp>().is_ok(), "{registry}");
    assert_eq!(
        &fields[1..],
        [
            "enroll",
            format!("server={}", e.id).as_str(),
            format!("key={}", pki::fingerprint_sha256(e.key.public_key_der())).as_str()
        ]
    );
}

/// Jeton inconnu, ou pas encore utilise (aucune cle liee) : refuse.
#[tokio::test]
async fn enroll_without_consumed_token_is_refused() {
    let e = Enroll::new().await;
    let unknown = CertRequest::enroll(e.id, uuid::Uuid::new_v4(), &e.csr).unwrap();
    e.assert_refused(&unknown, "jeton de jonction inconnu")
        .await;

    let unused = insert_token(
        &e.db,
        &Token {
            server_id: ServerId::new(),
            used: false,
            spki_sha256: None,
            expires_in: 3000.0,
        },
    )
    .await;
    let server: ServerId = sqlx::query_scalar("SELECT server_id FROM join_tokens WHERE id = $1")
        .bind(unused)
        .fetch_one(&e.db)
        .await
        .unwrap();
    let request = CertRequest::enroll(server, unused, &e.csr).unwrap();
    let report = e.sign(&request).await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0]
            .1
            .contains("jeton de jonction non utilise"),
        "{report:?}"
    );
    assert_eq!(token_issue(&e.db, unused).await, (false, None));
    assert!(!response_path(&e.data.0, &server.to_string()).exists());
}

/// Jeton lie a une autre cle que celle de la CSR ; empreinte annoncee
/// differente de la cle de la CSR : refuses.
#[tokio::test]
async fn enroll_with_other_spki_is_refused() {
    let e = Enroll::new().await;
    let other = pki::AgentKey::generate().unwrap();
    // CSR d'une autre cle, annoncee correctement : le jeton ne la lie pas.
    let request = CertRequest::enroll(e.id, e.token, &other.csr_pem().unwrap()).unwrap();
    e.assert_refused(&request, "jeton de jonction lie a une autre cle")
        .await;
    // Empreinte annoncee autre que celle de la cle de la CSR.
    let mut request = e.request();
    request.public_key_sha256 = pki::fingerprint_sha256(other.public_key_der());
    e.assert_refused(
        &request,
        "cle publique annoncee differente de celle de la CSR",
    )
    .await;
}

/// Serveur deja enregistre sous cet identifiant (meme revoque) : refuse.
#[tokio::test]
async fn enroll_for_an_existing_server_is_refused() {
    let e = Enroll::new().await;
    sqlx::query(
        "INSERT INTO servers (id, name, kind, cert_fingerprint, revoked_at) \
         VALUES ($1, 'noeud-1', 'remote', 'AA', now())",
    )
    .bind(e.id)
    .execute(&e.db)
    .await
    .unwrap();
    let report = e.sign(&e.request()).await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0].1.contains("deja enregistre"),
        "{report:?}"
    );
    assert_eq!(token_issue(&e.db, e.token).await, (false, None));
    assert!(!response_path(&e.data.0, &e.id.to_string()).exists());
    assert!(issued_log(&e.data.0).is_empty());
}

/// Meme demande traitee deux fois (ou une autre CSR de la meme cle) : un
/// seul certificat emis ; la seconde est refusee et ne remplace ni la
/// reponse ni le certificat note dans le jeton.
#[tokio::test]
async fn enroll_twice_is_refused_after_issue() {
    let e = Enroll::new().await;
    let request = e.request();
    assert_eq!(e.sign(&request).await.signed.len(), 1);
    let (issued, cert) = token_issue(&e.db, e.token).await;
    assert!(issued);
    let response = std::fs::read(response_path(&e.data.0, &e.id.to_string())).unwrap();

    let again = CertRequest::enroll(e.id, e.token, &e.key.csr_pem().unwrap()).unwrap();
    for replay in [request, again] {
        let report = e.sign(&replay).await;
        assert!(report.signed.is_empty(), "{report:?}");
        assert!(
            report.refused[0]
                .1
                .contains("certificat deja emis pour ce jeton"),
            "{report:?}"
        );
        assert_eq!(token_issue(&e.db, e.token).await, (true, cert.clone()));
        assert_eq!(
            std::fs::read(response_path(&e.data.0, &e.id.to_string())).unwrap(),
            response
        );
        assert_eq!(issued_log(&e.data.0).lines().count(), 1);
    }
}

/// Jeton expire depuis plus de 10 minutes : refuse ; expire depuis moins
/// (signature en retard sur la route d'enrolement) : signe.
#[tokio::test]
async fn enroll_with_token_expired_over_10_minutes_is_refused() {
    let e = Enroll::new().await;
    sqlx::query("UPDATE join_tokens SET expires_at = now() - interval '11 minutes' WHERE id = $1")
        .bind(e.token)
        .execute(&e.db)
        .await
        .unwrap();
    e.assert_refused(&e.request(), "jeton de jonction expire")
        .await;

    sqlx::query("UPDATE join_tokens SET expires_at = now() - interval '5 minutes' WHERE id = $1")
        .bind(e.token)
        .execute(&e.db)
        .await
        .unwrap();
    let report = e.sign(&e.request()).await;
    assert_eq!(report.signed, vec![e.id.to_string()], "{report:?}");
}

/// CSR dont la signature est fausse, CSR d'une cle RSA : refusees.
#[tokio::test]
async fn enroll_with_invalid_csr_is_refused() {
    use base64::Engine;
    let e = Enroll::new().await;
    let (_, block) = x509_parser::pem::parse_x509_pem(e.csr.as_bytes()).unwrap();
    let mut der = block.contents;
    let last = der.len() - 1;
    der[last] ^= 0x01;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&der);
    let mut forged = String::from("-----BEGIN CERTIFICATE REQUEST-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        forged.push_str(std::str::from_utf8(chunk).unwrap());
        forged.push('\n');
    }
    forged.push_str("-----END CERTIFICATE REQUEST-----\n");
    assert!(CertRequest::enroll(e.id, e.token, &forged).is_none());

    let fingerprint = pki::fingerprint_sha256(e.key.public_key_der());
    for csr in [forged, RSA_CSR_PEM.to_string()] {
        let mut request = e.request();
        request.csr_pem = Some(csr);
        request.public_key_sha256 = fingerprint.clone();
        e.assert_refused(&request, "CSR invalide").await;
    }
}

/// CSR RSA 2048 (`openssl req -new -newkey rsa:2048`, cle jetee), reprise
/// de `crates/pki/tests/ca.rs`.
const RSA_CSR_PEM: &str = "-----BEGIN CERTIFICATE REQUEST-----
MIICWDCCAUACAQAwEzERMA8GA1UEAwwIcnNhLXRlc3QwggEiMA0GCSqGSIb3DQEB
AQUAA4IBDwAwggEKAoIBAQC37zw5pyYrzfSGM92A1/k1ajJk4XrPQ2KTjjfFB/mV
ZFiF7CqugiyYrovck43pRG1YRc3CuGu6NUfHmX9WIRnT7GPtdMIHy8If5yzm68RT
Jw0BduAY+hfh7teBRw9WHDPiynBlDpFpIIY2qEH3gJQAZZdza/oSIHEVF6b3sRsO
CQ/Hc2wJE7pIQx/wz23xRgtbHP1sm7agEojqVJfUE/UJOs6dr1Vc0tHOEzf4dxdj
AxYD39wTwkkyvYR1x1Q9CS38wuohMqbT7m8UggLT4+37773+kA38Cdfi/51iN2l3
/+He0LlprZ6DT2DoOBwQy3BN3y78DIv+1zxL0AXXtixjAgMBAAGgADANBgkqhkiG
9w0BAQsFAAOCAQEAlTUv9P/nJeebhYYJf3AVCRIVBraTHYLolRa1rLUVAIFyf1f9
7210u9l0wxCbn4ubr9LmhDBis8+DPig9eXbc8l9gyYBmWKep28X1J/3AAWKKeAiu
2t5SvkGGSPc55nCEDAXEQ2tuwgZ7i3namVUBjBj653NaaEGjXE7utMQA5wtdbLae
sjxgGw5W1x5uax6p+Ye+nBkIAAURigB6bAINXUmVrHfJzxHfXF676iIOgHta0XuC
XA1mWyABPrIg5OIY5DvIRfGGOcVGVjoWX8RogaVcUKGSyqFN2Jx/aTz1yJkT3s6N
qfLK9mtt0psOzSv5+oRmZ7dxJaxOZ85/xTy19w==
-----END CERTIFICATE REQUEST-----
";

/// Identifiant de serveur de la demande (et nom du fichier) autre que celui
/// du jeton : refuse.
#[tokio::test]
async fn enroll_for_another_server_than_the_token_is_refused() {
    let e = Enroll::new().await;
    let other = ServerId::new();
    let request = CertRequest::enroll(other, e.token, &e.csr).unwrap();
    let report = e.sign(&request).await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0]
            .1
            .contains("jeton de jonction d'un autre serveur"),
        "{report:?}"
    );
    assert!(!response_path(&e.data.0, &other.to_string()).exists());
    assert_eq!(token_issue(&e.db, e.token).await, (false, None));
    assert!(!server_exists(&e.db, other).await);
}

/// Formes refusees : certificat joint, champ manquant, nom de fichier
/// autre que le serveur ; champs d'enrolement dans un renouvellement.
#[tokio::test]
async fn enroll_with_wrong_shape_is_refused() {
    let e = Enroll::new().await;
    let mut with_cert = e.request();
    let cert = e.ca.issue_agent_cert(e.id, e.key.public_key_der()).unwrap();
    with_cert.cert_pem = Some(cert.cert_pem.clone());
    e.assert_refused(&with_cert, "demande d'enrolement avec un certificat joint")
        .await;

    let mut no_token = e.request();
    no_token.join_token_id = None;
    e.assert_refused(&no_token, "demande d'enrolement incomplete")
        .await;
    let mut no_csr = e.request();
    no_csr.csr_pem = None;
    e.assert_refused(&no_csr, "demande d'enrolement incomplete")
        .await;

    // Nom de fichier : celui d'un autre serveur.
    let requests = e.data.0.join(signer::REQUESTS_DIR);
    std::fs::create_dir_all(&requests).unwrap();
    std::fs::write(
        requests.join(format!("{}.json", ServerId::new())),
        serde_json::to_vec(&e.request()).unwrap(),
    )
    .unwrap();
    let report = signer::sign_requests(&e.db, &e.dir.0, &e.data.0)
        .await
        .unwrap();
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0].1.contains("nom de fichier different"),
        "{report:?}"
    );
    assert_eq!(token_issue(&e.db, e.token).await, (false, None));

    // Renouvellement qui porte des champs d'enrolement : refuse.
    let id = ServerId::new();
    let registered = e.ca.issue_agent_cert(id, e.key.public_key_der()).unwrap();
    servers::register_local(&e.db, &registered.cert_pem)
        .await
        .unwrap();
    let mut renewal =
        CertRequest::agent(id, &pki::der_from_pem(&registered.cert_pem).unwrap()).unwrap();
    renewal.join_token_id = Some(e.token);
    renewal.csr_pem = Some(e.csr.clone());
    let report = e.sign(&renewal).await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0].1.contains("champs d'enrolement"),
        "{report:?}"
    );
    assert_eq!(next_fingerprint(&e.db, id).await, None);
}

/// Cle deja certifiee par un autre jeton : refusee (une cle, un serveur).
#[tokio::test]
async fn enroll_with_a_key_already_enrolled_is_refused() {
    let e = Enroll::new().await;
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
    let second = ServerId::new();
    let token = insert_token(
        &e.db,
        &Token {
            server_id: second,
            used: true,
            spki_sha256: Some(pki::fingerprint_sha256(e.key.public_key_der())),
            expires_in: 3000.0,
        },
    )
    .await;
    let report = e
        .sign(&CertRequest::enroll(second, token, &e.csr).unwrap())
        .await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0]
            .1
            .contains("cle publique deja enrolee (registre)"),
        "{report:?}"
    );
    assert_eq!(token_issue(&e.db, token).await, (false, None));
    assert_eq!(issued_log(&e.data.0).lines().count(), 1);
}

/// Pendant une rotation de la CA : comme un renouvellement d'agent, le
/// certificat est signe par la CA suivante.
#[tokio::test]
async fn enroll_during_rotation_uses_the_next_ca() {
    let e = Enroll::new().await;
    let next = Ca::generate("instance suivante").unwrap();
    signer::write_next_ca(&e.dir.0, &next, "").unwrap();
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
    let (_, pem) = signer::read_response(&e.data.0, &e.id.to_string())
        .unwrap()
        .unwrap();
    let der = pki::der_from_pem(&pem).unwrap();
    assert!(pki::issued_by(
        &pki::der_from_pem(next.cert_pem()).unwrap(),
        &der
    ));
}

/// Journal d'emission : cree en 0600, ajout seulement ; un lien symbolique
/// a sa place n'est jamais suivi (rien n'est emis).
#[cfg(unix)]
#[tokio::test]
async fn issued_log_is_private_and_never_follows_a_link() {
    use std::os::unix::fs::PermissionsExt;
    let e = Enroll::new().await;
    let elsewhere = common::TempDir::new();
    let target = elsewhere.0.join("cible");
    std::fs::write(&target, "").unwrap();
    std::os::unix::fs::symlink(&target, e.data.0.join(signer::ISSUED_LOG)).unwrap();
    let report = e.sign(&e.request()).await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0].1.contains("journal d'emission"),
        "{report:?}"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "");
    assert_eq!(token_issue(&e.db, e.token).await, (false, None));
    assert!(!response_path(&e.data.0, &e.id.to_string()).exists());

    std::fs::remove_file(e.data.0.join(signer::ISSUED_LOG)).unwrap();
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
    let path = e.data.0.join(signer::ISSUED_LOG);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o600);
    assert_eq!(issued_log(&e.data.0).lines().count(), 1);
}

// --- Registre root des enrolements (revue T05, I1 et M3) ---------------------

/// Nouveau jeton consomme par `key` pour le serveur `id`.
async fn consumed_token(db: &sqlx::PgPool, id: ServerId, key: &pki::AgentKey) -> uuid::Uuid {
    insert_token(
        db,
        &Token {
            server_id: id,
            used: true,
            spki_sha256: Some(pki::fingerprint_sha256(key.public_key_der())),
            expires_in: 3000.0,
        },
    )
    .await
}

/// Service compromis : il efface la ligne `servers` et le jeton d'un
/// serveur enrole, puis fabrique un jeton pour le meme identifiant (cle a
/// lui) ou pour un identifiant neuf avec la meme cle. Le registre root fait
/// foi : refuse, rien d'emis ni d'inscrit.
#[tokio::test]
async fn enrolled_id_is_refused_even_after_the_database_is_erased() {
    let e = Enroll::new().await;
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
    sqlx::query("DELETE FROM join_tokens")
        .execute(&e.db)
        .await
        .unwrap();
    assert!(!server_exists(&e.db, e.id).await);
    let before = registry(&e.dir.0);

    let attacker = pki::AgentKey::generate().unwrap();
    let token = consumed_token(&e.db, e.id, &attacker).await;
    let request = CertRequest::enroll(e.id, token, &attacker.csr_pem().unwrap()).unwrap();
    let report = e.sign(&request).await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0].1.contains("deja enrole (registre)"),
        "{report:?}"
    );
    assert_eq!(token_issue(&e.db, token).await, (false, None));

    // Meme cle, identifiant neuf.
    let other = ServerId::new();
    let token = consumed_token(&e.db, other, &e.key).await;
    let report = e
        .sign(&CertRequest::enroll(other, token, &e.csr).unwrap())
        .await;
    assert!(
        report.refused[0]
            .1
            .contains("cle publique deja enrolee (registre)"),
        "{report:?}"
    );
    assert_eq!(token_issue(&e.db, token).await, (false, None));
    assert_eq!(registry(&e.dir.0), before, "rien d'inscrit");
    assert_eq!(issued_log(&e.data.0).lines().count(), 1);
}

/// Identifiant de l'agent local : refuse, meme sans ligne `servers`.
/// L'agent local est inscrit au registre (ligne `local`) d'apres le
/// certificat de son propre dossier, une seule fois, et y reste : le service
/// peut remplacer ou supprimer `agents/local.crt`, rien n'y change.
#[tokio::test]
async fn local_agent_id_is_refused() {
    let e = Enroll::new().await;
    assert_eq!(
        signer::seed_enrolled(&e.dir.0, &e.agent.0).unwrap(),
        Some(e.local)
    );
    assert_eq!(
        signer::seed_enrolled(&e.dir.0, &e.agent.0).unwrap(),
        Some(e.local),
        "une fois"
    );
    assert_eq!(local_lines(&e.dir.0).len(), 1);
    assert!(local_lines(&e.dir.0)[0].contains(&format!("server={} ", e.local)));

    // Service compromis : certificat local remplace par celui d'un autre
    // identifiant, puis supprime ; le registre garde le vrai.
    let local_crt = e.dir.0.join(servers::LOCAL_AGENT_CERT);
    let decoy_key = pki::AgentKey::generate().unwrap();
    let decoy =
        e.ca.issue_agent_cert(ServerId::new(), decoy_key.public_key_der())
            .unwrap();
    std::fs::write(&local_crt, &decoy.cert_pem).unwrap();
    let attacker = pki::AgentKey::generate().unwrap();
    let token = consumed_token(&e.db, e.local, &attacker).await;
    for remove in [false, true] {
        if remove {
            std::fs::remove_file(&local_crt).unwrap();
        }
        let request = CertRequest::enroll(e.local, token, &attacker.csr_pem().unwrap()).unwrap();
        let report = e.sign(&request).await;
        assert!(report.signed.is_empty(), "{report:?}");
        assert!(
            report.refused[0].1.contains("de l'agent local"),
            "{report:?}"
        );
        assert_eq!(token_issue(&e.db, token).await, (false, None));
        assert_eq!(enrolled_lines(&e.dir.0, e.local), 0);
    }
    assert_eq!(local_lines(&e.dir.0).len(), 1);
}

/// Premier passage : l'agent local est inscrit avant tout enrolement, qui
/// reste possible pour un autre identifiant.
#[tokio::test]
async fn local_agent_is_seeded_on_first_enroll() {
    let e = Enroll::new().await;
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
    let registry = registry(&e.dir.0);
    let kinds: Vec<&str> = registry
        .lines()
        .map(|l| l.split(' ').nth(1).unwrap())
        .collect();
    assert_eq!(kinds, ["local", "enroll"], "{registry}");
    assert!(registry.contains(&format!("server={} ", e.local)));
}

/// Deux enrolements distincts : deux lignes ajoutees au registre (apres
/// celle de l'agent local).
#[tokio::test]
async fn two_enrollments_are_both_registered() {
    let e = Enroll::new().await;
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
    let (second, key, token) = e.another().await;
    let report = e
        .sign(&CertRequest::enroll(second, token, &key.csr_pem().unwrap()).unwrap())
        .await;
    assert_eq!(report.signed, vec![second.to_string()], "{report:?}");
    assert_eq!(enrolled_lines(&e.dir.0, e.id), 1);
    assert_eq!(enrolled_lines(&e.dir.0, second), 1);
    assert_eq!(registry(&e.dir.0).lines().count(), 3);
    assert_eq!(issued_log(&e.data.0).lines().count(), 2);
}

/// Registre illisible (contenu non UTF-8, ligne mal formee, derniere ligne
/// incomplete, dossier a sa place) : refus, rien d'emis. Sous Unix, le
/// fichier est mis en 0600 : c'est bien son contenu qui est refuse, pas ses
/// droits.
#[tokio::test]
async fn unreadable_registry_refuses_enrollment() {
    let e = Enroll::new().await;
    let path = e.dir.0.join(signer::ENROLLED_REGISTRY);
    for content in [
        &b"\xff\xfe\n"[..],
        b"pas une ligne\n",
        b"2026-12-04T00:00:00Z enroll",
    ] {
        std::fs::write(&path, content).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        e.assert_refused(&e.request(), "registre des enrolements")
            .await;
        let report = e.sign(&e.request()).await;
        assert!(
            !report.refused[0].1.contains("droits 0600"),
            "refus du contenu, pas des droits : {report:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), content, "registre intact");
    }
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    e.assert_refused(&e.request(), "registre des enrolements")
        .await;
    std::fs::remove_dir(&path).unwrap();
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
}

// --- Revue T05, tour 2 ------------------------------------------------------

/// I2 : tant que l'agent local n'est pas inscrit au registre, tout
/// enrolement est refuse (refus ferme). La copie `agents/local.crt`, au
/// service, ne suffit pas a l'inscrire : seul le certificat du dossier de
/// l'agent compte.
#[tokio::test]
async fn enroll_is_refused_until_the_local_agent_is_registered() {
    let e = Enroll::new().await;
    std::fs::remove_file(e.agent.0.join(signer::AGENT_CERT)).unwrap();
    for keep_copy in [true, false] {
        if !keep_copy {
            std::fs::remove_file(e.dir.0.join(servers::LOCAL_AGENT_CERT)).unwrap();
        }
        e.assert_refused(&e.request(), "agent local non inscrit")
            .await;
        assert!(local_lines(&e.dir.0).is_empty(), "rien d'inscrit");
    }
    // L'attaque de la revue : identifiant local, cle de l'attaquant.
    let attacker = pki::AgentKey::generate().unwrap();
    let token = consumed_token(&e.db, e.local, &attacker).await;
    let request = CertRequest::enroll(e.local, token, &attacker.csr_pem().unwrap()).unwrap();
    let report = e.sign(&request).await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0].1.contains("agent local non inscrit"),
        "{report:?}"
    );
    assert_eq!(token_issue(&e.db, token).await, (false, None));

    // Certificat de l'agent remis (dossier de l'agent) : inscrit, puis
    // l'enrolement passe.
    let local_key = pki::AgentKey::generate().unwrap();
    let cert =
        e.ca.issue_agent_cert(e.local, local_key.public_key_der())
            .unwrap();
    std::fs::write(e.agent.0.join(signer::AGENT_CERT), &cert.cert_pem).unwrap();
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
    assert_eq!(local_lines(&e.dir.0).len(), 1);
}

/// I2 : le service remplace `agents/local.crt` par le certificat d'un autre
/// identifiant avant la graine : l'agent local inscrit reste celui de son
/// propre dossier, et son identifiant reste refuse.
#[tokio::test]
async fn seed_ignores_the_service_copy_of_the_local_certificate() {
    let e = Enroll::new().await;
    let decoy_id = ServerId::new();
    let decoy_key = pki::AgentKey::generate().unwrap();
    let decoy =
        e.ca.issue_agent_cert(decoy_id, decoy_key.public_key_der())
            .unwrap();
    std::fs::write(e.dir.0.join(servers::LOCAL_AGENT_CERT), &decoy.cert_pem).unwrap();
    let attacker = pki::AgentKey::generate().unwrap();
    let token = consumed_token(&e.db, e.local, &attacker).await;
    let request = CertRequest::enroll(e.local, token, &attacker.csr_pem().unwrap()).unwrap();
    let report = e.sign(&request).await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(
        report.refused[0].1.contains("de l'agent local"),
        "{report:?}"
    );
    assert_eq!(token_issue(&e.db, token).await, (false, None));
    let lines = local_lines(&e.dir.0);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].contains(&format!("server={} ", e.local)),
        "{lines:?}"
    );
}

/// I3 : rotation de la CA terminee apres l'inscription de l'agent local.
/// `agents/local.crt` est encore celui de l'ancienne CA (la rotation ne le
/// reecrit pas), l'agent a renouvele son propre certificat : l'enrolement
/// d'un identifiant neuf passe, signe par la nouvelle CA, et l'identifiant
/// local reste refuse.
#[tokio::test]
async fn enroll_after_a_ca_rotation_is_accepted() {
    let e = Enroll::new().await;
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);

    // Fin de rotation : la suivante devient la CA courante, l'ancienne
    // disparait.
    let next = Ca::generate("instance suivante").unwrap();
    std::fs::write(e.dir.0.join("ca/ca.crt"), next.cert_pem()).unwrap();
    with_ca_key(&e.dir.0, &next);
    let local_key = pki::AgentKey::generate().unwrap();
    let renewed = next
        .issue_agent_cert(e.local, local_key.public_key_der())
        .unwrap();
    std::fs::write(e.agent.0.join(signer::AGENT_CERT), &renewed.cert_pem).unwrap();

    let (id, key, token) = e.another().await;
    let report = e
        .sign(&CertRequest::enroll(id, token, &key.csr_pem().unwrap()).unwrap())
        .await;
    assert_eq!(report.signed, vec![id.to_string()], "{report:?}");
    let (_, pem) = signer::read_response(&e.data.0, &id.to_string())
        .unwrap()
        .unwrap();
    assert!(pki::issued_by(
        &pki::der_from_pem(next.cert_pem()).unwrap(),
        &pki::der_from_pem(&pem).unwrap()
    ));

    let attacker = pki::AgentKey::generate().unwrap();
    let token = consumed_token(&e.db, e.local, &attacker).await;
    let report = e
        .sign(&CertRequest::enroll(e.local, token, &attacker.csr_pem().unwrap()).unwrap())
        .await;
    assert!(
        report.refused[0].1.contains("de l'agent local"),
        "{report:?}"
    );
    assert_eq!(local_lines(&e.dir.0).len(), 1);
}

/// I1 : l'ecriture au journal d'emission echoue (un dossier occupe sa
/// place) : refus, et rien n'est inscrit au registre ; le meme serveur
/// reessaie ensuite avec le meme jeton et obtient son certificat.
#[tokio::test]
async fn issued_log_failure_registers_nothing() {
    let e = Enroll::new().await;
    let path = e.data.0.join(signer::ISSUED_LOG);
    std::fs::create_dir(&path).unwrap();
    e.assert_refused(&e.request(), "journal d'emission").await;
    std::fs::remove_dir(&path).unwrap();
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
    assert_eq!(enrolled_lines(&e.dir.0, e.id), 1);
}

/// m1 : panne apres l'inscription au registre (validation en base perdue) :
/// le meme couple (identifiant, cle) est accepte de nouveau avec son jeton,
/// sans seconde ligne au registre. Un autre identifiant pour cette cle, ou
/// une autre cle pour cet identifiant, restent refuses.
#[tokio::test]
async fn same_id_and_key_are_accepted_again_after_a_failure() {
    let e = Enroll::new().await;
    signer::seed_enrolled(&e.dir.0, &e.agent.0).unwrap();
    let key = pki::fingerprint_sha256(e.key.public_key_der());
    let mut registry_file = std::fs::OpenOptions::new()
        .append(true)
        .open(e.dir.0.join(signer::ENROLLED_REGISTRY))
        .unwrap();
    std::io::Write::write_all(
        &mut registry_file,
        format!("2026-12-04T00:00:00Z enroll server={} key={key}\n", e.id).as_bytes(),
    )
    .unwrap();
    drop(registry_file);

    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
    assert_eq!(enrolled_lines(&e.dir.0, e.id), 1, "pas de seconde ligne");
    let (issued, cert) = token_issue(&e.db, e.token).await;
    assert!(issued && cert.is_some());

    let other = ServerId::new();
    let token = consumed_token(&e.db, other, &e.key).await;
    let report = e
        .sign(&CertRequest::enroll(other, token, &e.csr).unwrap())
        .await;
    assert!(
        report.refused[0].1.contains("cle publique deja enrolee"),
        "{report:?}"
    );
}

/// m3 : dossier `ca/` modifiable par le groupe ou les autres : registre non
/// digne de confiance, enrolement refuse.
#[cfg(unix)]
#[tokio::test]
async fn writable_ca_dir_refuses_enrollment() {
    use std::os::unix::fs::PermissionsExt;
    let e = Enroll::new().await;
    let ca = e.dir.0.join("ca");
    std::fs::set_permissions(&ca, std::fs::Permissions::from_mode(0o770)).unwrap();
    e.assert_refused(&e.request(), "registre des enrolements")
        .await;
    std::fs::set_permissions(&ca, std::fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
}

/// Registre remplace par un lien symbolique, ou fichier qui n'est pas celui
/// du signataire (0644, deux liens durs) : refus sans suivre le lien, rien
/// d'emis.
#[cfg(unix)]
#[tokio::test]
async fn registry_link_or_foreign_file_refuses_enrollment() {
    use std::os::unix::fs::PermissionsExt;
    let e = Enroll::new().await;
    let path = e.dir.0.join(signer::ENROLLED_REGISTRY);
    let elsewhere = common::TempDir::new();
    let target = elsewhere.0.join("cible");
    std::fs::write(&target, "").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    e.assert_refused(&e.request(), "registre des enrolements")
        .await;
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "");
    std::fs::remove_file(&path).unwrap();

    std::fs::write(&path, "").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    e.assert_refused(&e.request(), "registre des enrolements")
        .await;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let second = elsewhere.0.join("second-lien");
    std::fs::hard_link(&path, &second).unwrap();
    e.assert_refused(&e.request(), "registre des enrolements")
        .await;
    std::fs::remove_file(&second).unwrap();
    assert_eq!(e.sign(&e.request()).await.signed.len(), 1);
}

/// Journal d'emission preexistant qui n'est pas celui du signataire (0644,
/// deux liens durs) : refus, rien d'emis ni d'inscrit.
#[cfg(unix)]
#[tokio::test]
async fn foreign_issued_log_refuses_enrollment() {
    use std::os::unix::fs::PermissionsExt;
    let e = Enroll::new().await;
    let path = e.data.0.join(signer::ISSUED_LOG);
    std::fs::write(&path, "").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    e.assert_refused(&e.request(), "journal d'emission").await;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let elsewhere = common::TempDir::new();
    let second = elsewhere.0.join("second-lien");
    std::fs::hard_link(&path, &second).unwrap();
    e.assert_refused(&e.request(), "journal d'emission").await;
}

/// Reponse impossible a ecrire apres la validation (un dossier non vide
/// occupe `<id>.crt`) : l'enrolement est rapporte « emis, reponse non
/// ecrite », pas refuse ; le certificat est dans le jeton et au registre.
#[tokio::test]
async fn unwritten_response_is_reported_as_issued() {
    let e = Enroll::new().await;
    let blocker = response_path(&e.data.0, &e.id.to_string());
    std::fs::create_dir_all(&blocker).unwrap();
    std::fs::write(blocker.join("x"), "x").unwrap();
    let report = e.sign(&e.request()).await;
    assert!(report.signed.is_empty(), "{report:?}");
    assert!(report.refused.is_empty(), "{report:?}");
    assert_eq!(report.issued_unwritten.len(), 1, "{report:?}");
    assert_eq!(report.issued_unwritten[0].0, e.id.to_string());
    assert!(
        report.issued_unwritten[0]
            .1
            .contains("join_tokens.cert_pem")
    );
    let (issued, cert) = token_issue(&e.db, e.token).await;
    assert!(issued && cert.is_some());
    assert_eq!(enrolled_lines(&e.dir.0, e.id), 1);
}

/// Demande `link` ou `panel` portant des champs d'enrolement : refusee.
#[tokio::test]
async fn own_requests_with_enroll_fields_are_refused() {
    let e = Enroll::new().await;
    for (usage, crt) in [
        (Usage::Link, transport::LINK_CRT),
        (Usage::Panel, certs::PANEL_CRT),
    ] {
        let pem = std::fs::read_to_string(e.dir.0.join(crt)).unwrap();
        let mut request = CertRequest::own(usage, &pem).unwrap();
        request.csr_pem = Some(e.csr.clone());
        let report = e.sign(&request).await;
        assert!(report.signed.is_empty(), "{report:?}");
        assert!(
            report.refused[0].1.contains("champs d'enrolement"),
            "{report:?}"
        );
        let mut request = CertRequest::own(usage, &pem).unwrap();
        request.join_token_id = Some(e.token);
        let report = e.sign(&request).await;
        assert!(
            report.refused[0].1.contains("champs d'enrolement"),
            "{report:?}"
        );
        assert!(!response_path(&e.data.0, &request.name()).exists());
    }
}

/// Non-regression : un renouvellement d'agent ecrit par une version
/// precedente du service (JSON sans les champs d'enrolement) est toujours
/// lu et signe ; une demande de renouvellement s'ecrit toujours sans eux.
#[tokio::test]
async fn renewal_requests_still_work() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    with_ca_key(&dir.0, &ca);
    let data = common::TempDir::new();
    let id = ServerId::new();
    let key = pki::AgentKey::generate().unwrap();
    let cert = ca.issue_agent_cert(id, key.public_key_der()).unwrap();
    servers::register_local(&db, &cert.cert_pem).await.unwrap();
    let der = pki::der_from_pem(&cert.cert_pem).unwrap();

    let written = serde_json::to_value(CertRequest::agent(id, &der).unwrap()).unwrap();
    let keys: Vec<&String> = written.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "cert_pem",
            "public_key_sha256",
            "request_id",
            "server_id",
            "usage"
        ],
        "forme inchangee"
    );

    let request_id = uuid::Uuid::new_v4();
    let literal = format!(
        r#"{{"request_id":"{request_id}","usage":"agent","server_id":"{id}","public_key_sha256":"{}","cert_pem":{}}}"#,
        pki::fingerprint_sha256(key.public_key_der()),
        serde_json::to_string(&cert.cert_pem).unwrap()
    );
    let requests = data.0.join(signer::REQUESTS_DIR);
    std::fs::create_dir_all(&requests).unwrap();
    std::fs::write(requests.join(format!("{id}.json")), literal).unwrap();

    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert_eq!(report.signed, vec![id.to_string()], "{report:?}");
    let (answered, pem) = signer::read_response(&data.0, &id.to_string())
        .unwrap()
        .unwrap();
    assert_eq!(answered, request_id);
    let new_der = pki::der_from_pem(&pem).unwrap();
    assert_eq!(pki::public_key_der(&new_der).unwrap(), key.public_key_der());
    assert_eq!(
        next_fingerprint(&db, id).await,
        Some(pki::fingerprint_sha256(&new_der))
    );
    assert!(
        issued_log(&data.0).is_empty(),
        "renouvellements hors du journal d'emission"
    );
}

/// Fichiers `.rs` sous `dir`, recursivement : (chemin, contenu).
fn rust_sources(dir: &Path) -> Vec<(std::path::PathBuf, String)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            out.push((path, text));
        }
    }
    out
}

/// Entrees que le signataire ne peut pas supprimer (dossier non vide nomme
/// `*.json`) : mises de cote dans `cert-rejected/`, le motif du `.path` ne
/// correspond plus, une seule fois dans le rapport ; les vraies demandes du
/// meme passage sont traitees.
#[tokio::test]
async fn signer_sets_aside_what_it_cannot_remove() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    with_ca_key(&dir.0, &ca);
    let data = common::TempDir::new();
    let renewals = Renewals::new(&dir.0, &data.0);
    let later = certs::now_unix() + 700 * 86_400;
    assert_eq!(renewals.request_own(later).len(), 2);
    let stuck = data
        .0
        .join(signer::REQUESTS_DIR)
        .join(format!("{}.json", ServerId::new()));
    std::fs::create_dir(&stuck).unwrap();
    std::fs::write(stuck.join("x"), "x").unwrap();

    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert_eq!(report.signed.len(), 2, "{:?}", report.refused);
    assert_eq!(report.refused.len(), 1, "{:?}", report.refused);
    assert_eq!(report.set_aside.len(), 1, "{:?}", report.set_aside);
    assert!(!stuck.exists());
    assert!(
        !signer::has_requests(&data.0).unwrap(),
        "plus rien pour le .path"
    );
    let rejected: Vec<_> = std::fs::read_dir(data.0.join(signer::REJECTED_DIR))
        .unwrap()
        .collect();
    assert_eq!(rejected.len(), 1);
    // Passage suivant : rien a refaire ni a journaliser.
    let again = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert!(again.signed.is_empty() && again.refused.is_empty() && again.set_aside.is_empty());
}

/// Noms non UTF-8 en `.json` : jamais convertis (la suppression du nom
/// converti ne toucherait rien). Un fichier est supprime par son nom exact ;
/// un dossier non vide est mis de cote ; dans les deux cas le `.path` ne
/// trouve plus rien.
#[cfg(unix)]
#[tokio::test]
async fn signer_sets_aside_non_utf8_names() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    with_ca_key(&dir.0, &ca);
    let data = common::TempDir::new();
    let requests = data.0.join(signer::REQUESTS_DIR);
    std::fs::create_dir_all(&requests).unwrap();
    let rejected = data.0.join(signer::REJECTED_DIR);

    // Fichier ordinaire au nom non UTF-8 : supprime par son nom exact.
    let odd_file = requests.join(OsStr::from_bytes(b"\xff\xfe.json"));
    std::fs::write(&odd_file, "{}").unwrap();
    assert!(signer::has_requests(&data.0).unwrap());
    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert!(report.set_aside.is_empty(), "{report:?}");
    assert!(
        report.signed.is_empty() && report.refused.is_empty(),
        "{report:?}"
    );
    assert!(!odd_file.exists());
    assert!(
        !signer::has_requests(&data.0).unwrap(),
        "plus rien pour le .path"
    );
    assert!(!rejected.exists(), "rien a mettre de cote");

    // Dossier non vide au nom non UTF-8 : impossible a supprimer, mis de cote.
    let odd_dir = requests.join(OsStr::from_bytes(b"\xfd.json"));
    std::fs::create_dir(&odd_dir).unwrap();
    std::fs::write(odd_dir.join("x"), "x").unwrap();
    assert!(signer::has_requests(&data.0).unwrap());
    let report = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert_eq!(report.set_aside.len(), 1, "{report:?}");
    assert!(!odd_dir.exists());
    assert!(
        !signer::has_requests(&data.0).unwrap(),
        "plus rien pour le .path"
    );
    assert_eq!(std::fs::read_dir(&rejected).unwrap().count(), 1);
    // Une seule fois dans le journal : le passage suivant ne voit plus rien.
    let again = signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    assert!(again.set_aside.is_empty(), "{again:?}");
}

/// Reponse d'une autre demande (course : ancienne reponse restee sur
/// disque) : ignoree, le certificat n'est pas installe.
#[tokio::test]
async fn response_to_another_request_is_ignored() {
    let (db, _guard) = common::database().await;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    let data = common::TempDir::new();
    let renewals = Renewals::new(&dir.0, &data.0);
    let later = certs::now_unix() + 700 * 86_400;
    assert_eq!(renewals.request_own(later).len(), 2);
    // Reponse signee pour une demande anterieure (autre identifiant).
    let link_pem = std::fs::read_to_string(dir.0.join(transport::LINK_CRT)).unwrap();
    let stale = CertRequest::own(Usage::Link, &link_pem).unwrap();
    std::fs::remove_file(request_path(&data.0, "link")).unwrap();
    signer::write_request(&data.0, &stale).unwrap();
    with_ca_key(&dir.0, &ca);
    signer::sign_requests(&db, &dir.0, &data.0).await.unwrap();
    let before = std::fs::read_to_string(dir.0.join(transport::LINK_CRT)).unwrap();
    assert_eq!(
        renewals.install_own_responses(certs::now_unix()),
        vec![certs::PANEL_CRT]
    );
    assert_eq!(
        std::fs::read_to_string(dir.0.join(transport::LINK_CRT)).unwrap(),
        before
    );
}

/// Dossier de la CA d'une installation anterieure (compte du service) :
/// cle remise au proprietaire du signataire en 0600, certificat en 0640
/// (groupe conserve : le service le lit), dossier en 0750 (le service ne
/// peut plus y remplacer ni supprimer de fichier) ; un lien est refuse.
#[cfg(unix)]
#[test]
fn ca_is_hardened_in_place() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    let path = dir.0.join(certs::CA_KEY);
    let crt = dir.0.join("ca/ca.crt");
    std::fs::write(&path, ca.key_pem().as_bytes()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    std::fs::set_permissions(&crt, std::fs::Permissions::from_mode(0o666)).unwrap();
    std::fs::set_permissions(dir.0.join("ca"), std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(signer::harden_ca(&dir.0).unwrap());
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&crt), 0o640);
    assert_eq!(mode(&dir.0.join("ca")), 0o750);
    assert!(!signer::harden_ca(&dir.0).unwrap(), "deja fait");
    certs::load_ca(&dir.0).unwrap();

    std::fs::remove_file(&path).unwrap();
    let elsewhere = common::TempDir::new();
    std::fs::write(elsewhere.0.join("k"), "x").unwrap();
    std::os::unix::fs::symlink(elsewhere.0.join("k"), &path).unwrap();
    assert!(signer::harden_ca(&dir.0).is_err());
    assert!(certs::load_ca(&dir.0).is_err());
}

/// Dossier de configuration d'une installation anterieure (au compte du
/// service) : remis au proprietaire du signataire, groupe de `ca/`, 0750 ;
/// le service le traverse mais ne peut plus y renommer `ca/`. Un lien est
/// refuse.
#[cfg(unix)]
#[test]
fn config_dir_is_hardened_in_place() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    let ca = Ca::generate("instance").unwrap();
    let dir = config_dir(&ca);
    std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(signer::harden_config_dir(&dir.0).unwrap());
    assert_eq!(mode(&dir.0), 0o750);
    // Groupe de `ca/` (celui du service), jamais un autre.
    use std::os::unix::fs::MetadataExt;
    let gid = |p: &Path| std::fs::metadata(p).unwrap().gid();
    assert_eq!(gid(&dir.0), gid(&dir.0.join("ca")));
    assert!(!signer::harden_config_dir(&dir.0).unwrap(), "deja fait");

    let elsewhere = common::TempDir::new();
    let link = elsewhere.0.join("lien");
    std::os::unix::fs::symlink(&dir.0, &link).unwrap();
    assert!(signer::harden_config_dir(&link).is_err());
}
