//! `AgentConfig::from_env` de bout en bout : `agent.env` lu dans le dossier
//! de `CIPHERA_AGENT_DIR`. Dans un sous-processus (ce meme binaire de test),
//! pour ne pas modifier l'environnement partage des autres tests.

use ciphera_agent::config::{AgentConfig, ENV_FILE};
use proto::NodeRole;

const CHILD: &str = "CIPHERA_TEST_ENV_FILE_CHILD";

/// Partie executee dans le sous-processus : affiche la configuration lue.
#[test]
fn child_reads_the_config() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    match AgentConfig::from_env() {
        Ok(c) => println!(
            "@@OK role={} addr={} name={}",
            matches!(c.role, NodeRole::Node),
            c.control_addr,
            c.server_name
        ),
        Err(e) => println!("@@ERR {e}"),
    }
}

fn run_child(dir: &std::path::Path, extra: &[(&str, &str)]) -> String {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "child_reads_the_config",
        "--nocapture",
        "--test-threads=1",
    ])
    .env(CHILD, "1")
    .env("CIPHERA_AGENT_DIR", dir);
    for var in [
        "CIPHERA_AGENT_ROLE",
        "CIPHERA_AGENT_CONTROL_ADDR",
        "CIPHERA_AGENT_SERVER_NAME",
    ] {
        cmd.env_remove(var);
    }
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.split_once("@@").map(|(_, r)| r.to_string()))
        .unwrap_or_default()
}

#[test]
fn from_env_reads_agent_env_in_the_agent_dir() {
    let dir = std::env::temp_dir().join(format!("ciphera-env-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Sans fichier : plan de controle par defaut.
    assert_eq!(
        run_child(&dir, &[]),
        "OK role=false addr=127.0.0.1:7443 name=localhost"
    );
    std::fs::write(
        dir.join(ENV_FILE),
        "CIPHERA_AGENT_ROLE=node\n\
         CIPHERA_AGENT_CONTROL_ADDR=203.0.113.7:7443\n\
         CIPHERA_AGENT_SERVER_NAME=localhost\n",
    )
    .unwrap();
    assert_eq!(
        run_child(&dir, &[]),
        "OK role=true addr=203.0.113.7:7443 name=localhost"
    );
    // L'environnement du service l'emporte.
    assert_eq!(
        run_child(&dir, &[("CIPHERA_AGENT_CONTROL_ADDR", "10.0.0.2:7443")]),
        "OK role=true addr=10.0.0.2:7443 name=localhost"
    );
    // Variable etrangere : l'agent ne demarre pas.
    std::fs::write(dir.join(ENV_FILE), "LD_PRELOAD=/tmp/x.so\n").unwrap();
    assert_eq!(run_child(&dir, &[]), "ERR agent.env invalide");
    std::fs::remove_dir_all(&dir).unwrap();
}
