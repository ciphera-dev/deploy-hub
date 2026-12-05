//! Voie B : groupe X25519MLKEM768 « maison » au-dessus de ring (X25519) et de
//! libcrux-ml-kem (ML-KEM-768, Rust pur). Format copie de la reference
//! d'interoperabilite (rustls 0.23.46, src/crypto/aws_lc_rs/pq/{mod,hybrid}.rs) :
//! - part client  = mlkem768_ek (1184) || x25519_pk (32)
//! - part serveur = mlkem768_ct (1088) || x25519_pk (32)
//! - secret       = mlkem768_ss (32)   || x25519_ss (32)
//! Aleas tires par ring::rand::SystemRandom.

use libcrux_ml_kem::mlkem768;
use ring::rand::{SecureRandom, SystemRandom};
use rustls::crypto::{ActiveKeyExchange, CompletedKeyExchange, SharedSecret, SupportedKxGroup};
use rustls::{Error, NamedGroup, PeerMisbehaved, ProtocolVersion};

const X25519_LEN: usize = 32;
const EK_LEN: usize = 1184;
const CT_LEN: usize = 1088;

fn invalid() -> Error {
    Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare)
}

fn random<const L: usize>() -> Result<[u8; L], Error> {
    let mut b = [0u8; L];
    SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| Error::FailedToGetRandomBytes)?;
    Ok(b)
}

#[derive(Debug)]
pub struct X25519MlKem768Maison;

pub static X25519MLKEM768_MAISON: &dyn SupportedKxGroup = &X25519MlKem768Maison;

fn classical() -> &'static dyn SupportedKxGroup {
    rustls::crypto::ring::kx_group::X25519
}

impl SupportedKxGroup for X25519MlKem768Maison {
    // Client : genere les deux paires, annonce ek || x25519_pk.
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let x = classical().start()?;
        let kp = mlkem768::generate_key_pair(random::<64>()?);
        let mut pub_key = Vec::with_capacity(EK_LEN + X25519_LEN);
        pub_key.extend_from_slice(kp.public_key().as_ref());
        pub_key.extend_from_slice(x.pub_key());
        Ok(Box::new(Actif { x, kp, pub_key }))
    }

    // Serveur : encapsule vers ek du client, X25519 ephemere, renvoie ct || x25519_pk.
    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if client_share.len() != EK_LEN + X25519_LEN {
            return Err(invalid());
        }
        let (ek, x_peer) = client_share.split_at(EK_LEN);
        let ek = mlkem768::MlKem768PublicKey::try_from(ek).map_err(|_| invalid())?;
        // Controle d'encapsulation exige par FIPS 203 (7.2).
        if !mlkem768::validate_public_key(&ek) {
            return Err(invalid());
        }
        let (ct, ss_pq) = mlkem768::encapsulate(&ek, random::<32>()?);
        let cl = classical().start_and_complete(x_peer)?;
        let mut pub_key = Vec::with_capacity(CT_LEN + X25519_LEN);
        pub_key.extend_from_slice(ct.as_ref());
        pub_key.extend_from_slice(&cl.pub_key);
        let mut secret = Vec::with_capacity(64);
        secret.extend_from_slice(&ss_pq);
        secret.extend_from_slice(cl.secret.secret_bytes());
        Ok(CompletedKeyExchange {
            group: NamedGroup::X25519MLKEM768,
            pub_key,
            secret: SharedSecret::from(secret),
        })
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

struct Actif {
    x: Box<dyn ActiveKeyExchange>,
    kp: mlkem768::MlKem768KeyPair,
    pub_key: Vec<u8>,
}

impl ActiveKeyExchange for Actif {
    // Client : recoit ct || x25519_pk du serveur.
    fn complete(self: Box<Self>, peer: &[u8]) -> Result<SharedSecret, Error> {
        if peer.len() != CT_LEN + X25519_LEN {
            return Err(invalid());
        }
        let (ct, x_peer) = peer.split_at(CT_LEN);
        let ct = mlkem768::MlKem768Ciphertext::try_from(ct).map_err(|_| invalid())?;
        let ss_pq = mlkem768::decapsulate(self.kp.private_key(), &ct);
        let ss_x = self.x.complete(x_peer)?;
        let mut secret = Vec::with_capacity(64);
        secret.extend_from_slice(&ss_pq);
        secret.extend_from_slice(ss_x.secret_bytes());
        Ok(SharedSecret::from(secret))
    }

    fn pub_key(&self) -> &[u8] {
        &self.pub_key
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}
