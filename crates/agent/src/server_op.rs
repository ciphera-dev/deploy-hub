//! Actions serveur refusees par l'agent lui-meme, avec un refus explicite
//! pour que le plan de controle ne les attende pas :
//! - `ControlToAgent::ServerOp` (v7, non signee) : toujours, et sur un
//!   serveur distant parce qu'elle n'est pas signee (l'assistant root
//!   n'execute que des ordres signes, voir `nodeop`) ;
//! - `ControlToAgent::SignedServerOp` (v8) : sur le serveur du plan de
//!   controle (aucun assistant root), ou hors limites.

use proto::{AgentToControl, ControlToAgent, ServerOpOutcome};

/// Raison du refus d'une action serveur valide.
pub const UNSUPPORTED: &str = "action non prise en charge";
/// Raison du refus d'une action non signee sur un serveur distant.
pub const UNSIGNED: &str = "ordre non signé par le panneau : refusé (mettre à jour le plan de \
                            contrôle)";

/// Reponse a une action serveur (`None` pour tout autre ordre) : refus
/// « hors limites » si l'ordre ne passe pas sa validation ; sinon, sur un
/// serveur distant (`node`), refus d'une action non signee, et ailleurs
/// « action non prise en charge ». Jamais d'execution.
pub fn reply(msg: &ControlToAgent, node: bool) -> Option<AgentToControl> {
    let (op_id, unsigned) = match msg {
        ControlToAgent::ServerOp { op_id, .. } => (*op_id, true),
        ControlToAgent::SignedServerOp { signed } => (signed.op_id, false),
        _ => return None,
    };
    let reason = match msg.validate() {
        Err(e) => format!("ordre hors limites : {e}"),
        Ok(()) if unsigned && node => UNSIGNED.to_string(),
        Ok(()) => UNSUPPORTED.to_string(),
    };
    Some(AgentToControl::ServerOpResult {
        op_id,
        outcome: ServerOpOutcome::Refused(reason),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{MAX_SSH_KEY_LEN, ServerOp};
    use shared::ids::ServerId;
    use shared::opsig::{SigningKey, sign};

    fn order(op: ServerOp) -> (ControlToAgent, AgentToControl) {
        let op_id = ServerId::new().0;
        let msg = ControlToAgent::ServerOp { op_id, op };
        (
            msg,
            AgentToControl::ServerOpResult {
                op_id,
                outcome: ServerOpOutcome::Done,
            },
        )
    }

    fn signed_order(op: ServerOp) -> (ControlToAgent, AgentToControl) {
        let (key, _) = SigningKey::generate().unwrap();
        let op_id = ServerId::new().0;
        let signed = sign(
            &key,
            op_id,
            ServerId::new().0,
            1,
            proto::encode_server_op(&op).unwrap(),
        )
        .unwrap();
        (
            ControlToAgent::SignedServerOp { signed },
            AgentToControl::ServerOpResult {
                op_id,
                outcome: ServerOpOutcome::Done,
            },
        )
    }

    fn refusal(reply: Option<AgentToControl>) -> (proto::AgentToControl, String) {
        match reply {
            Some(AgentToControl::ServerOpResult {
                op_id,
                outcome: ServerOpOutcome::Refused(reason),
            }) => (
                AgentToControl::ServerOpResult {
                    op_id,
                    outcome: ServerOpOutcome::Done,
                },
                reason,
            ),
            other => panic!("refus attendu, obtenu : {other:?}"),
        }
    }

    fn all_ops() -> Vec<ServerOp> {
        vec![
            ServerOp::Reboot,
            ServerOp::SystemUpdate,
            ServerOp::AgentUpdate {
                version: "0.2.0".into(),
            },
            ServerOp::SetSshKeys {
                keys: vec!["ssh-ed25519 AAAA admin".into()],
            },
            ServerOp::ResetRootPassword,
        ]
    }

    #[test]
    fn valid_server_op_is_refused_as_unsupported() {
        for op in all_ops() {
            let (msg, same_id) = order(op);
            let (got, reason) = refusal(reply(&msg, false));
            assert_eq!(got, same_id);
            assert_eq!(reason, UNSUPPORTED);
            assert_eq!(reason, "action non prise en charge");
        }
    }

    /// I2 : sur un serveur distant, une action non signee n'est jamais
    /// transmise a l'assistant root.
    #[test]
    fn unsigned_server_op_on_a_node_is_refused() {
        for op in all_ops() {
            let (msg, same_id) = order(op);
            let (got, reason) = refusal(reply(&msg, true));
            assert_eq!(got, same_id);
            assert_eq!(reason, UNSIGNED);
        }
    }

    /// Ordre signe sur le serveur du plan de controle : pas d'assistant root.
    #[test]
    fn signed_server_op_without_root_helper_is_refused() {
        for op in all_ops() {
            let (msg, same_id) = signed_order(op);
            let (got, reason) = refusal(reply(&msg, false));
            assert_eq!(got, same_id);
            assert_eq!(reason, UNSUPPORTED);
        }
    }

    #[test]
    fn out_of_bounds_server_op_is_refused_with_its_reason() {
        let (msg, same_id) = order(ServerOp::SetSshKeys {
            keys: vec!["k".repeat(MAX_SSH_KEY_LEN + 1)],
        });
        for node in [false, true] {
            let (got, reason) = refusal(reply(&msg, node));
            assert_eq!(got, same_id);
            assert!(reason.starts_with("ordre hors limites"), "{reason}");
            assert!(reason.contains("cle SSH trop longue"), "{reason}");
        }
    }

    #[test]
    fn other_orders_get_no_server_op_reply() {
        assert_eq!(reply(&ControlToAgent::RequestMetrics, true), None);
    }
}
