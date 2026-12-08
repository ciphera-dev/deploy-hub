//! Ordres signes des actions root d'un serveur distant (decision « Actions
//! root des noeuds » : revue T12, I2).
//!
//! Le plan de controle signe chaque action serveur dans une enveloppe
//! [`SignedOp`] : algorithme, `op_id`, serveur vise, echeance courte
//! ([`OP_TTL`]) et action encodee par l'appelant (postcard de
//! `proto::ServerOp`, octets signes tels quels). L'agent du noeud la passe
//! telle quelle a l'assistant root, qui la verifie ([`verify`]) avec la cle
//! publique ecrite par `ciphera-agent join` (root) : le compte de l'agent ne
//! peut donc ni forger ni modifier une action.
//!
//! Octets signes ([`signed_bytes`]), encodage fixe sans ambiguite :
//! `ciphera-opsig-v1\0`, octet d'algorithme, `op_id` (16 octets),
//! `server_id` (16 octets), `not_after` (u64 gros-boutiste, secondes Unix),
//! longueur de l'action (u32 gros-boutiste), action.
//!
//! Algorithme : Ed25519 (aws-lc-rs, deja la bibliotheque cryptographique de
//! Ciphera) ; le champ [`Alg`] permet d'ajouter ML-DSA sans changer
//! l'enveloppe.
//!
//! Fonctionnalite `opsig-types` : enveloppe, octets signes et erreurs, sans
//! cryptographie (protocole, decodeur fuzze). Fonctionnalite `opsig` : cles,
//! `sign` et `verify` (aws-lc-rs).

use std::fmt;
use std::time::Duration;

#[cfg(feature = "opsig")]
use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
#[cfg(feature = "opsig")]
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[cfg(feature = "opsig")]
use zeroize::Zeroizing;

/// Duree de validite d'un ordre signe.
pub const OP_TTL: Duration = Duration::from_secs(10 * 60);
/// Avance d'horloge toleree du plan de controle sur le noeud : une echeance
/// plus lointaine que `now + OP_TTL + MAX_CLOCK_SKEW` est refusee.
pub const MAX_CLOCK_SKEW: Duration = Duration::from_secs(2 * 60);
/// Taille maximale de l'action encodee (64 cles SSH de 1 Kio et marge).
pub const MAX_OP_BYTES: usize = 96 * 1024;
/// Taille maximale d'une signature (Ed25519 : 64 octets ; marge pour
/// ML-DSA).
pub const MAX_SIGNATURE_BYTES: usize = 8 * 1024;
/// Prefixe de domaine des octets signes.
const DOMAIN: &[u8] = b"ciphera-opsig-v1\0";
/// Prefixe de la forme texte d'une cle publique.
#[cfg(feature = "opsig")]
const ED25519_TEXT: &str = "ed25519";
#[cfg(feature = "opsig")]
const ED25519_PUBLIC_LEN: usize = 32;
/// Taille maximale d'une cle privee PKCS#8 relue.
#[cfg(feature = "opsig")]
pub const MAX_PRIVATE_KEY_BYTES: usize = 1024;

/// Algorithme de signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Alg {
    Ed25519,
}

impl Alg {
    fn tag(self) -> u8 {
        match self {
            Self::Ed25519 => 1,
        }
    }
}

/// Action serveur signee par le plan de controle.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedOp {
    pub alg: Alg,
    pub op_id: Uuid,
    /// Serveur vise (identifiant de son certificat d'agent).
    pub server_id: Uuid,
    /// Echeance (secondes Unix) : refusee apres.
    pub not_after: u64,
    /// Action encodee (postcard de `proto::ServerOp`), signee telle quelle.
    #[serde(with = "bytes_b64")]
    pub op: Vec<u8>,
    #[serde(with = "bytes_b64")]
    pub signature: Vec<u8>,
}

impl fmt::Debug for SignedOp {
    // Ni l'action (cles SSH) ni la signature dans les journaux.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignedOp")
            .field("alg", &self.alg)
            .field("op_id", &self.op_id)
            .field("server_id", &self.server_id)
            .field("not_after", &self.not_after)
            .field("op_len", &self.op.len())
            .finish_non_exhaustive()
    }
}

impl SignedOp {
    /// Tailles bornees ([`MAX_OP_BYTES`], [`MAX_SIGNATURE_BYTES`]).
    pub fn within_bounds(&self) -> bool {
        self.op.len() <= MAX_OP_BYTES && self.signature.len() <= MAX_SIGNATURE_BYTES
    }
}

/// Octets : base64 standard en JSON (fichier de demande de l'agent),
/// octets bruts en postcard (lien QUIC).
mod bytes_b64 {
    use super::STANDARD;
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            s.serialize_str(&STANDARD.encode(v))
        } else {
            s.serialize_bytes(v)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        use serde::de::Error;
        if d.is_human_readable() {
            let text = String::deserialize(d)?;
            STANDARD.decode(text).map_err(D::Error::custom)
        } else {
            serde_bytes_vec(d)
        }
    }

    fn serde_bytes_vec<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("des octets")
            }
            fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                Ok(v.to_vec())
            }
            fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
                Ok(v)
            }
        }
        d.deserialize_byte_buf(V)
    }
}

/// Refus d'un ordre signe (texte sans secret, repris dans le resultat).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpSigError {
    /// Algorithme non pris en charge par cette cle.
    Algorithm,
    /// Action ou signature trop longue.
    TooLong,
    /// Signature invalide (autre cle, ordre modifie, non signe).
    Signature,
    /// Ordre destine a un autre serveur.
    OtherServer,
    /// Echeance depassee.
    Expired,
    /// Echeance trop lointaine (plus que [`OP_TTL`] + [`MAX_CLOCK_SKEW`]).
    TooFarAhead,
    /// Generation ou lecture de cle.
    Key,
}

impl fmt::Display for OpSigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Algorithm => "algorithme de signature non pris en charge",
            Self::TooLong => "ordre ou signature trop long",
            Self::Signature => "signature invalide (ordre non signé par le panneau ou modifié)",
            Self::OtherServer => "ordre destiné à un autre serveur",
            Self::Expired => "ordre expiré",
            Self::TooFarAhead => "échéance de l'ordre trop lointaine (horloges décalées ?)",
            Self::Key => "clé de signature illisible",
        })
    }
}

impl std::error::Error for OpSigError {}

/// Octets signes (voir le module).
pub fn signed_bytes(
    alg: Alg,
    op_id: Uuid,
    server_id: Uuid,
    not_after: u64,
    op: &[u8],
) -> Result<Vec<u8>, OpSigError> {
    if op.len() > MAX_OP_BYTES {
        return Err(OpSigError::TooLong);
    }
    let len = u32::try_from(op.len()).map_err(|_| OpSigError::TooLong)?;
    let mut out = Vec::with_capacity(DOMAIN.len() + 1 + 16 + 16 + 8 + 4 + op.len());
    out.extend_from_slice(DOMAIN);
    out.push(alg.tag());
    out.extend_from_slice(op_id.as_bytes());
    out.extend_from_slice(server_id.as_bytes());
    out.extend_from_slice(&not_after.to_be_bytes());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(op);
    Ok(out)
}

/// Cle privee du plan de controle (Ed25519).
#[cfg(feature = "opsig")]
pub struct SigningKey {
    pair: Ed25519KeyPair,
}

#[cfg(feature = "opsig")]
impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey")
            .field("public", &self.public_key().to_text())
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "opsig")]
impl SigningKey {
    /// Nouvelle cle, et sa forme PKCS#8 (a garder en 0600).
    pub fn generate() -> Result<(SigningKey, Zeroizing<Vec<u8>>), OpSigError> {
        let pair = Ed25519KeyPair::generate().map_err(|_| OpSigError::Key)?;
        let pkcs8 = pair.to_pkcs8().map_err(|_| OpSigError::Key)?;
        let der = Zeroizing::new(pkcs8.as_ref().to_vec());
        Ok((SigningKey { pair }, der))
    }

    /// Cle relue (PKCS#8 DER).
    pub fn from_pkcs8(der: &[u8]) -> Result<SigningKey, OpSigError> {
        if der.len() > MAX_PRIVATE_KEY_BYTES {
            return Err(OpSigError::Key);
        }
        Ed25519KeyPair::from_pkcs8(der)
            .or_else(|_| Ed25519KeyPair::from_pkcs8_maybe_unchecked(der))
            .map(|pair| SigningKey { pair })
            .map_err(|_| OpSigError::Key)
    }

    pub fn public_key(&self) -> PublicKey {
        let mut bytes = [0u8; ED25519_PUBLIC_LEN];
        bytes.copy_from_slice(self.pair.public_key().as_ref());
        PublicKey {
            alg: Alg::Ed25519,
            bytes,
        }
    }
}

/// Cle publique de verification (forme texte : `ed25519 <base64>`).
#[cfg(feature = "opsig")]
#[derive(Clone, PartialEq, Eq)]
pub struct PublicKey {
    alg: Alg,
    bytes: [u8; ED25519_PUBLIC_LEN],
}

#[cfg(feature = "opsig")]
impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text())
    }
}

#[cfg(feature = "opsig")]
impl PublicKey {
    pub fn alg(&self) -> Alg {
        self.alg
    }

    /// `ed25519 <base64 standard de 32 octets>`, sans fin de ligne.
    pub fn to_text(&self) -> String {
        format!("{ED25519_TEXT} {}", STANDARD.encode(self.bytes))
    }

    /// Forme exacte de [`PublicKey::to_text`] (une fin de ligne toleree).
    pub fn parse(text: &str) -> Option<PublicKey> {
        let line = text.strip_suffix('\n').unwrap_or(text);
        let (alg, b64) = line.split_once(' ')?;
        if alg != ED25519_TEXT {
            return None;
        }
        let raw = STANDARD.decode(b64).ok()?;
        let bytes: [u8; ED25519_PUBLIC_LEN] = raw.try_into().ok()?;
        let key = PublicKey {
            alg: Alg::Ed25519,
            bytes,
        };
        // Forme canonique seulement (aucun blanc ni rembourrage different).
        (key.to_text() == line).then_some(key)
    }
}

/// Signe `op` (action deja encodee) pour `server_id`, valable jusqu'a
/// `not_after` (secondes Unix).
#[cfg(feature = "opsig")]
pub fn sign(
    key: &SigningKey,
    op_id: Uuid,
    server_id: Uuid,
    not_after: u64,
    op: Vec<u8>,
) -> Result<SignedOp, OpSigError> {
    let msg = signed_bytes(Alg::Ed25519, op_id, server_id, not_after, &op)?;
    let signature = key.pair.sign(&msg).as_ref().to_vec();
    Ok(SignedOp {
        alg: Alg::Ed25519,
        op_id,
        server_id,
        not_after,
        op,
        signature,
    })
}

/// Verifie l'ordre : algorithme de la cle, tailles, signature, serveur vise,
/// echeance (`now`, secondes Unix). Rend l'action encodee.
#[cfg(feature = "opsig")]
pub fn verify<'a>(
    key: &PublicKey,
    expected_server: Uuid,
    now: u64,
    signed: &'a SignedOp,
) -> Result<&'a [u8], OpSigError> {
    if signed.alg != key.alg {
        return Err(OpSigError::Algorithm);
    }
    if !signed.within_bounds() {
        return Err(OpSigError::TooLong);
    }
    let msg = signed_bytes(
        signed.alg,
        signed.op_id,
        signed.server_id,
        signed.not_after,
        &signed.op,
    )?;
    UnparsedPublicKey::new(&ED25519, &key.bytes)
        .verify(&msg, &signed.signature)
        .map_err(|_| OpSigError::Signature)?;
    if signed.server_id != expected_server {
        return Err(OpSigError::OtherServer);
    }
    if now > signed.not_after {
        return Err(OpSigError::Expired);
    }
    let horizon = now
        .saturating_add(OP_TTL.as_secs())
        .saturating_add(MAX_CLOCK_SKEW.as_secs());
    if signed.not_after > horizon {
        return Err(OpSigError::TooFarAhead);
    }
    Ok(&signed.op)
}

#[cfg(all(test, feature = "opsig"))]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn fixture() -> (SigningKey, Uuid, SignedOp) {
        let (key, _) = SigningKey::generate().unwrap();
        let server = Uuid::new_v4();
        let signed = sign(
            &key,
            Uuid::new_v4(),
            server,
            NOW + OP_TTL.as_secs(),
            b"action".to_vec(),
        )
        .unwrap();
        (key, server, signed)
    }

    #[test]
    fn valid_order_passes() {
        let (key, server, signed) = fixture();
        assert_eq!(
            verify(&key.public_key(), server, NOW, &signed).unwrap(),
            b"action"
        );
    }

    #[test]
    fn forged_orders_are_refused() {
        let (key, server, signed) = fixture();
        let pk = key.public_key();
        let (other_key, _) = SigningKey::generate().unwrap();
        // Autre cle.
        assert_eq!(
            verify(&other_key.public_key(), server, NOW, &signed),
            Err(OpSigError::Signature)
        );
        // Non signe.
        let mut unsigned = signed.clone();
        unsigned.signature.clear();
        assert_eq!(
            verify(&pk, server, NOW, &unsigned),
            Err(OpSigError::Signature)
        );
        // Modifie apres signature : action, op_id, serveur, echeance.
        let mut m = signed.clone();
        m.op = b"autre".to_vec();
        assert_eq!(verify(&pk, server, NOW, &m), Err(OpSigError::Signature));
        let mut m = signed.clone();
        m.op_id = Uuid::new_v4();
        assert_eq!(verify(&pk, server, NOW, &m), Err(OpSigError::Signature));
        let mut m = signed.clone();
        m.server_id = Uuid::new_v4();
        assert_eq!(verify(&pk, server, NOW, &m), Err(OpSigError::Signature));
        let mut m = signed.clone();
        m.not_after += 1;
        assert_eq!(verify(&pk, server, NOW, &m), Err(OpSigError::Signature));
        // Autre serveur (signature valide).
        assert_eq!(
            verify(&pk, Uuid::new_v4(), NOW, &signed),
            Err(OpSigError::OtherServer)
        );
        // Expire.
        assert_eq!(
            verify(&pk, server, NOW + OP_TTL.as_secs() + 1, &signed),
            Err(OpSigError::Expired)
        );
        // Echeance trop lointaine.
        let far = sign(
            &key,
            Uuid::new_v4(),
            server,
            NOW + OP_TTL.as_secs() + MAX_CLOCK_SKEW.as_secs() + 1,
            vec![],
        )
        .unwrap();
        assert_eq!(verify(&pk, server, NOW, &far), Err(OpSigError::TooFarAhead));
        // Trop long.
        let mut long = signed.clone();
        long.op = vec![0; MAX_OP_BYTES + 1];
        assert_eq!(verify(&pk, server, NOW, &long), Err(OpSigError::TooLong));
    }

    #[test]
    fn signed_bytes_are_unambiguous() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let x = signed_bytes(Alg::Ed25519, a, b, 1, b"ab").unwrap();
        let y = signed_bytes(Alg::Ed25519, a, b, 1, b"a").unwrap();
        assert_ne!(x, y);
        assert!(x.starts_with(DOMAIN));
        assert_eq!(x.len(), DOMAIN.len() + 1 + 16 + 16 + 8 + 4 + 2);
    }

    #[test]
    fn keys_round_trip() {
        let (key, der) = SigningKey::generate().unwrap();
        let again = SigningKey::from_pkcs8(&der).unwrap();
        assert_eq!(key.public_key(), again.public_key());
        let text = key.public_key().to_text();
        assert_eq!(PublicKey::parse(&text), Some(key.public_key()));
        assert_eq!(
            PublicKey::parse(&format!("{text}\n")),
            Some(key.public_key())
        );
        for bad in [
            "",
            "ed25519",
            "rsa AAAA",
            &format!(" {text}"),
            &format!("{text} "),
            &format!("{text}\n\n"),
            "ed25519 AAAA",
        ] {
            assert_eq!(PublicKey::parse(bad), None, "{bad:?}");
        }
        assert!(SigningKey::from_pkcs8(b"pas une cle").is_err());
    }

    #[test]
    fn json_uses_base64_and_round_trips() {
        let (_, _, signed) = fixture();
        let json = serde_json::to_string(&signed).unwrap();
        assert!(json.contains(&STANDARD.encode(b"action")), "{json}");
        let back: SignedOp = serde_json::from_str(&json).unwrap();
        assert_eq!(back, signed);
        assert!(!format!("{signed:?}").contains("signature: ["));
    }
}
