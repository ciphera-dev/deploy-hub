//! Actions serveur (`ControlToAgent::ServerOp`, protocole v7) refusees : sur
//! le serveur du plan de controle (aucun assistant root, voir `nodeop`, qui
//! les execute sur un serveur distant), ou hors limites. Le refus est
//! explicite, pour que le plan de controle ne les attende pas.

use proto::{AgentToControl, ControlToAgent, ServerOpOutcome};

/// Raison du refus d'une action serveur valide.
pub const UNSUPPORTED: &str = "action non prise en charge";

/// Reponse a un ordre `ServerOp` (`None` pour tout autre ordre) : refus
/// « hors limites » si l'ordre ne passe pas `ServerOp::validate`, sinon
/// « action non prise en charge ». Jamais d'execution.
pub fn reply(msg: &ControlToAgent) -> Option<AgentToControl> {
    let ControlToAgent::ServerOp { op_id, op } = msg else {
        return None;
    };
    let reason = match op.validate() {
        Err(e) => format!("ordre hors limites : {e}"),
        Ok(()) => UNSUPPORTED.to_string(),
    };
    Some(AgentToControl::ServerOpResult {
        op_id: *op_id,
        outcome: ServerOpOutcome::Refused(reason),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{MAX_SSH_KEY_LEN, ServerOp};
    use shared::ids::ServerId;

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

    #[test]
    fn valid_server_op_is_refused_as_unsupported() {
        for op in [
            ServerOp::Reboot,
            ServerOp::SystemUpdate,
            ServerOp::AgentUpdate {
                version: "0.2.0".into(),
            },
            ServerOp::SetSshKeys {
                keys: vec!["ssh-ed25519 AAAA admin".into()],
            },
            ServerOp::ResetRootPassword,
        ] {
            let (msg, same_id) = order(op);
            let (got, reason) = refusal(reply(&msg));
            assert_eq!(got, same_id);
            assert_eq!(reason, UNSUPPORTED);
            assert_eq!(reason, "action non prise en charge");
        }
    }

    #[test]
    fn out_of_bounds_server_op_is_refused_with_its_reason() {
        let (msg, same_id) = order(ServerOp::SetSshKeys {
            keys: vec!["k".repeat(MAX_SSH_KEY_LEN + 1)],
        });
        let (got, reason) = refusal(reply(&msg));
        assert_eq!(got, same_id);
        assert!(reason.starts_with("ordre hors limites"), "{reason}");
        assert!(reason.contains("cle SSH trop longue"), "{reason}");
    }

    #[test]
    fn other_orders_get_no_server_op_reply() {
        assert_eq!(reply(&ControlToAgent::RequestMetrics), None);
    }
}
