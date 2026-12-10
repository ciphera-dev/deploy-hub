//! Signature des actions serveur (decision « Actions root des noeuds »,
//! revue T12, I2) : le plan de controle signe chaque `ServerOp` destinee a
//! un serveur distant ([`OpSigner::order`]) ; l'assistant root du noeud
//! n'execute que les ordres signes par cette cle, pour son serveur, avant
//! leur echeance et une seule fois (`ciphera-agent node-op`).
//!
//! Cle Ed25519 ([`shared::opsig`]) gardee dans `tls/ops-sign.key`
//! ([`OPS_KEY_FILE`], PKCS#8 DER) : creee au premier demarrage du service
//! s'il n'y en a pas, en 0600 au compte du service (jamais lisible par un
//! autre compte), dans le seul dossier de configuration que le service peut
//! ecrire (`ReadWritePaths=` de `ciphera.service`). Relue sans suivre de
//! lien ; refusee si elle est ouverte au groupe ou aux autres, ou a un autre
//! compte. Sa cle publique est rendue a l'enrolement d'un noeud
//! (`ops_public_key`), qui l'ecrit en root.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use proto::{ControlToAgent, ServerOp};
use shared::opsig::{MAX_PRIVATE_KEY_BYTES, OP_TTL, OpSigError, PublicKey, SignedOp, SigningKey};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Cle privee de signature des ordres, relative au dossier de configuration.
pub const OPS_KEY_FILE: &str = "tls/ops-sign.key";
/// Message du refus `ops_signer_unavailable` (signataire absent), le meme
/// pour le panneau et `ciphera admin create-join-token`.
pub const OPS_SIGNER_UNAVAILABLE: &str = "La clé de signature des actions du panneau est \
     indisponible (voir le journal du service) : aucune action n'est envoyée aux serveurs.";

/// Signature d'un ordre impossible.
#[derive(Debug)]
pub enum SignError {
    /// Action hors limites (`ServerOp::validate`).
    Invalid(proto::Invalid),
    Sig(OpSigError),
}

impl std::fmt::Display for SignError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(e) => write!(f, "action hors limites : {e}"),
            Self::Sig(e) => write!(f, "signature de l'ordre : {e}"),
        }
    }
}

impl std::error::Error for SignError {}

/// Signataire des ordres du plan de controle.
pub struct OpSigner {
    key: SigningKey,
}

impl std::fmt::Debug for OpSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpSigner")
            .field("public", &self.public_key_text())
            .finish_non_exhaustive()
    }
}

impl OpSigner {
    /// Cle de [`OPS_KEY_FILE`] sous `config_dir`, creee si elle manque.
    pub fn load_or_create(config_dir: &Path) -> io::Result<OpSigner> {
        let path = config_dir.join(OPS_KEY_FILE);
        match read_key(&path, Owner::Current) {
            Ok(key) => return Ok(OpSigner { key }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let (key, der) = SigningKey::generate().map_err(io::Error::other)?;
        match write_new(&path, &der) {
            Ok(()) => Ok(OpSigner { key }),
            // Creee entre-temps (autre demarrage) : c'est elle qui compte.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                read_key(&path, Owner::Current).map(|key| OpSigner { key })
            }
            Err(e) => Err(e),
        }
    }

    /// Verifie, sans la creer ni la garder, que la cle de [`OPS_KEY_FILE`]
    /// sous `config_dir` est lisible par le service : memes controles qu'au
    /// demarrage (fichier ordinaire sans lien, ferme au groupe et aux
    /// autres, PKCS#8 Ed25519). Lance en root (`ciphera admin
    /// create-join-token`), le proprietaire n'est pas compare au compte
    /// courant : c'est celui du service, qui le verifie a son demarrage.
    pub fn check_key(config_dir: &Path) -> io::Result<()> {
        read_key(&config_dir.join(OPS_KEY_FILE), Owner::ServiceOrRoot).map(drop)
    }

    /// Cle jetable, en memoire seulement (tests).
    pub fn generate() -> OpSigner {
        let (key, _) = SigningKey::generate().expect("generation d'une cle Ed25519");
        OpSigner { key }
    }

    pub fn public_key(&self) -> PublicKey {
        self.key.public_key()
    }

    /// Forme texte (`ed25519 <base64>`), rendue a l'enrolement.
    pub fn public_key_text(&self) -> String {
        self.key.public_key().to_text()
    }

    /// Ordre signe pour `server_id`, valable [`OP_TTL`] a partir de `now`
    /// (secondes Unix).
    pub fn sign(
        &self,
        server_id: Uuid,
        op_id: Uuid,
        op: &ServerOp,
        now: u64,
    ) -> Result<SignedOp, SignError> {
        let bytes = proto::encode_server_op(op).map_err(SignError::Invalid)?;
        shared::opsig::sign(
            &self.key,
            op_id,
            server_id,
            now.saturating_add(OP_TTL.as_secs()),
            bytes,
        )
        .map_err(SignError::Sig)
    }

    /// Message a envoyer a l'agent du serveur (protocole v8) : l'action
    /// signee ([`OpSigner::sign`]). Un agent v7 ne la recoit jamais
    /// (`ControlToAgent::min_version`).
    pub fn order(
        &self,
        server_id: Uuid,
        op_id: Uuid,
        op: &ServerOp,
        now: u64,
    ) -> Result<ControlToAgent, SignError> {
        self.sign(server_id, op_id, op, now)
            .map(|signed| ControlToAgent::SignedServerOp { signed })
    }
}

/// Proprietaire admis de la cle.
#[derive(Clone, Copy)]
enum Owner {
    /// Le compte courant (le service).
    Current,
    /// Le compte courant ; tout compte si c'est root (verification par la
    /// ligne de commande, la cle restant au compte du service).
    ServiceOrRoot,
}

/// Cle relue sans suivre de lien : fichier ordinaire du compte courant
/// (voir [`Owner`]), ferme au groupe et aux autres, PKCS#8 Ed25519.
fn read_key(path: &Path, owner: Owner) -> io::Result<SigningKey> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        opts.custom_flags(flags.bits() as i32);
    }
    #[cfg(not(unix))]
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(io::Error::other(format!(
            "{} est un lien symbolique",
            path.display()
        )));
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other(format!(
            "{} n'est pas un fichier ordinaire",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 {
            return Err(io::Error::other(format!(
                "{} lisible par d'autres comptes (0600 attendu)",
                path.display()
            )));
        }
        let euid = rustix::process::geteuid();
        let any_owner = matches!(owner, Owner::ServiceOrRoot) && euid.is_root();
        if !any_owner && meta.uid() != euid.as_raw() {
            return Err(io::Error::other(format!(
                "{} n'appartient pas au compte du service",
                path.display()
            )));
        }
    }
    #[cfg(not(unix))]
    let _ = owner;
    let mut der = Zeroizing::new(Vec::new());
    file.take(MAX_PRIVATE_KEY_BYTES as u64 + 1)
        .read_to_end(&mut der)?;
    SigningKey::from_pkcs8(&der).map_err(|e| io::Error::other(format!("{} : {e}", path.display())))
}

/// Nouveau fichier en 0600 des sa creation : temporaire `create_new`, puis
/// lien dur vers la destination (qui echoue si elle existe : jamais
/// d'ecrasement).
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
    }
    let tmp = path.with_file_name(format!(".ops-sign.key.tmp-{}", Uuid::new_v4().simple()));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let written = (|| {
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let linked = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    linked?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ciphera-opsign-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("tls")).unwrap();
        dir
    }

    #[test]
    fn key_is_created_once_private_and_reloaded() {
        let dir = temp();
        let first = OpSigner::load_or_create(&dir).unwrap();
        let path = dir.join(OPS_KEY_FILE);
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let again = OpSigner::load_or_create(&dir).unwrap();
        assert_eq!(first.public_key(), again.public_key());
        assert!(first.public_key_text().starts_with("ed25519 "));
        // Aucun temporaire laisse.
        let names: Vec<String> = fs::read_dir(dir.join("tls"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["ops-sign.key"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unreadable_key_is_never_replaced() {
        let dir = temp();
        let path = dir.join(OPS_KEY_FILE);
        fs::write(&path, b"pas une cle").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(OpSigner::load_or_create(&dir).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"pas une cle");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn open_or_symlinked_key_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp();
        OpSigner::load_or_create(&dir).unwrap();
        let path = dir.join(OPS_KEY_FILE);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(OpSigner::load_or_create(&dir).is_err());
        // Lien vers une cle ailleurs : jamais suivi.
        let elsewhere = dir.join("ailleurs.key");
        fs::rename(&path, &elsewhere).unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        assert!(OpSigner::load_or_create(&dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Ordre accepte par la verification de l'assistant root, pour ce
    /// serveur seulement, valable `OP_TTL`.
    #[test]
    fn signed_orders_verify_for_their_server_only() {
        let signer = OpSigner::generate();
        let (server, op_id, now) = (Uuid::new_v4(), Uuid::new_v4(), 1_800_000_000);
        let op = ServerOp::SetSshKeys {
            keys: vec!["ssh-ed25519 AAAA admin".into()],
        };
        let ControlToAgent::SignedServerOp { signed } =
            signer.order(server, op_id, &op, now).unwrap()
        else {
            panic!("ordre signe attendu");
        };
        assert_eq!(signed.op_id, op_id);
        assert_eq!(signed.server_id, server);
        assert_eq!(signed.not_after, now + OP_TTL.as_secs());
        let bytes = shared::opsig::verify(&signer.public_key(), server, now, &signed).unwrap();
        assert_eq!(proto::decode_server_op(bytes).unwrap(), op);
        assert!(shared::opsig::verify(&signer.public_key(), Uuid::new_v4(), now, &signed).is_err());
        assert!(
            shared::opsig::verify(&OpSigner::generate().public_key(), server, now, &signed)
                .is_err()
        );
        // Action hors limites : jamais signee.
        let too_long = ServerOp::SetSshKeys {
            keys: vec!["k".repeat(proto::MAX_SSH_KEY_LEN + 1)],
        };
        assert!(matches!(
            signer.sign(server, op_id, &too_long, now),
            Err(SignError::Invalid(_))
        ));
    }
}
