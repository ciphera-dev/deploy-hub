//! Agent Ciphera : execute sur son noeud les ordres du plan de controle,
//! recus par le lien QUIC + mTLS du protocole `proto`, et pilote Docker par
//! son API (bollard).

pub mod backup;
pub mod build;
pub mod buildkit;
pub mod config;
pub mod database;
pub mod deploy;
pub mod docker;
pub mod egress;
pub mod infra;
pub mod join;
pub mod logs;
pub mod metrics;
pub mod nodeop;
pub mod ops;
#[cfg(unix)]
pub mod proxy_client;
pub mod reconcile;
pub mod routes;
pub mod server_op;
pub mod state;
pub mod transport;
