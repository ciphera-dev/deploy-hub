//! Types partages entre le control-plane, l'agent, le proxy et la CLI.

#[cfg(feature = "backups")]
pub mod backups;
pub mod compose_rules;
pub mod config;
#[cfg(feature = "databases")]
pub mod databases;
pub mod error;
pub mod ids;
pub mod images;
#[cfg(feature = "join")]
pub mod join;
#[cfg(feature = "latest")]
pub mod latest;
pub mod net;
#[cfg(feature = "opsig-types")]
pub mod opsig;
#[cfg(feature = "owner")]
pub mod owner;
#[cfg(feature = "age")]
pub mod secretbox;
#[cfg(feature = "ssh-key")]
pub mod ssh_key;
pub mod text;
#[cfg(feature = "tls")]
pub mod tls;
#[cfg(feature = "update")]
pub mod update;
pub mod validate;

pub const NAME: &str = "ciphera";
