//! Agents : lien QUIC + mTLS (protocole `proto`), registre des agents
//! connectes et serveurs enregistres en base.

pub mod admission;
pub mod certs;
pub mod enroll;
pub mod ops;
pub mod opsign;
pub mod registry;
pub mod rotation;
pub mod servers;
pub mod signer;
pub mod transport;
