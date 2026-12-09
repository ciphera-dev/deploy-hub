//! Assistant root du noeud (`ciphera-agent node-op`) : demandes deposees par
//! l'agent, passage du helper avec un executeur simule (aucune commande
//! reelle n'est lancee), resultats relus par l'agent.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ciphera_agent::nodeop::{
    self, Cmd, Helper, NodePaths, OpRequest, PackageManager, Runner, authorized_keys_with_block,
    validate_ssh_key,
};
use proto::{ServerOp, ServerOpOutcome};
use shared::opsig::{OP_TTL, SignedOp, SigningKey};
use uuid::Uuid;

// --- cles SSH de test ---------------------------------------------------------

fn ssh_string(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
}

fn key_line(kind: &str, blob: &[u8], comment: &str) -> String {
    format!("{kind} {} {comment}", STANDARD.encode(blob))
}

fn ed25519() -> String {
    let mut blob = Vec::new();
    ssh_string(&mut blob, b"ssh-ed25519");
    ssh_string(&mut blob, &[7u8; 32]);
    key_line("ssh-ed25519", &blob, "admin@poste")
}

fn ecdsa(curve: &str, point_len: usize) -> String {
    let kind = format!("ecdsa-sha2-{curve}");
    let mut point = vec![9u8; point_len];
    point[0] = 4;
    let mut blob = Vec::new();
    ssh_string(&mut blob, kind.as_bytes());
    ssh_string(&mut blob, curve.as_bytes());
    ssh_string(&mut blob, &point);
    key_line(&kind, &blob, "secours")
}

/// Cle RSA de `bits` bits (module au bit de poids fort pose, mpint avec son
/// zero de tete), sous le type interne `inner`.
fn rsa_as(bits: usize, inner: &str) -> String {
    let mut n = vec![0u8; bits / 8 + 1];
    n[1] = 0x80;
    n[bits / 8] = 1;
    let mut blob = Vec::new();
    ssh_string(&mut blob, inner.as_bytes());
    ssh_string(&mut blob, &[1, 0, 1]);
    ssh_string(&mut blob, &n);
    key_line("ssh-rsa", &blob, "rsa")
}

fn rsa(bits: usize) -> String {
    rsa_as(bits, "ssh-rsa")
}

#[test]
fn accepted_key_types() {
    for key in [
        ed25519(),
        ecdsa("nistp256", 65),
        ecdsa("nistp384", 97),
        ecdsa("nistp521", 133),
        rsa(3072),
        rsa(4096),
    ] {
        assert_eq!(validate_ssh_key(&key), Ok(()), "{key}");
    }
    // Sans commentaire.
    let bare = ed25519().rsplit_once(' ').unwrap().0.to_string();
    assert_eq!(validate_ssh_key(&bare), Ok(()));
}

#[test]
fn ssh_key_with_options_is_refused() {
    let key = ed25519();
    for line in [
        format!("command=\"/bin/sh\" {key}"),
        format!("from=\"10.0.0.1\" {key}"),
        format!("no-pty,{key}"),
        format!("restrict {key}"),
    ] {
        assert!(validate_ssh_key(&line).is_err(), "{line}");
    }
}

#[test]
fn ssh_key_with_newline_is_refused() {
    let key = ed25519();
    for line in [
        format!("{key}\n{key}"),
        format!("{key}\n"),
        format!("{key}\r"),
        format!("{key}\rcommand=\"x\""),
        format!("{key} commentaire\u{7}"),
        format!("{key} \u{202e}tnemmoc"),
        String::new(),
        "   ".to_string(),
    ] {
        assert!(validate_ssh_key(&line).is_err(), "{line:?}");
    }
}

#[test]
fn rsa_2048_is_refused() {
    assert!(validate_ssh_key(&rsa(2048)).is_err());
    assert!(validate_ssh_key(&rsa(3064)).is_err());
    assert_eq!(validate_ssh_key(&rsa(3072)), Ok(()));
}

#[test]
fn inner_type_must_match_and_blob_must_decode() {
    // Type annonce ssh-rsa, blob d'une autre cle.
    assert!(validate_ssh_key(&rsa_as(4096, "ssh-dss")).is_err());
    let ed = ed25519();
    let blob = ed.split(' ').nth(1).unwrap();
    assert!(validate_ssh_key(&format!("ssh-rsa {blob}")).is_err());
    assert!(validate_ssh_key("ssh-ed25519 pas-du-base64!").is_err());
    // Blob tronque, ou suivi d'octets en trop.
    let mut short = Vec::new();
    ssh_string(&mut short, b"ssh-ed25519");
    ssh_string(&mut short, &[7u8; 31]);
    assert!(validate_ssh_key(&key_line("ssh-ed25519", &short, "")).is_err());
    let mut long = Vec::new();
    ssh_string(&mut long, b"ssh-ed25519");
    ssh_string(&mut long, &[7u8; 32]);
    long.push(0);
    assert!(validate_ssh_key(&key_line("ssh-ed25519", &long, "c")).is_err());
    // Types non admis.
    assert!(validate_ssh_key(&ed.replacen("ssh-ed25519", "ssh-dss", 1)).is_err());
    // Trop longue.
    assert!(validate_ssh_key(&format!("{ed} {}", "a".repeat(1100))).is_err());
}

#[test]
fn block_is_replaced_and_other_lines_kept() {
    let old = ed25519();
    let new = ecdsa("nistp256", 65);
    let existing = format!(
        "# cle de l'hebergeur\nssh-ed25519 AAAAhebergeur hebergeur\n# BEGIN CIPHERA\n{old}\n# END CIPHERA\nssh-rsa AAAAapres apres\n"
    );
    let out = authorized_keys_with_block(&existing, std::slice::from_ref(&new));
    assert_eq!(
        out,
        format!(
            "# cle de l'hebergeur\nssh-ed25519 AAAAhebergeur hebergeur\nssh-rsa AAAAapres apres\n# BEGIN CIPHERA\n{new}\n# END CIPHERA\n"
        )
    );
    assert!(!out.contains(&old));
    // Rejouer donne le meme fichier.
    assert_eq!(authorized_keys_with_block(&out, &[new]), out);
    // Fichier sans bloc ni fin de ligne finale.
    let out = authorized_keys_with_block("ssh-ed25519 AAAAx x", std::slice::from_ref(&old));
    assert_eq!(
        out,
        format!("ssh-ed25519 AAAAx x\n# BEGIN CIPHERA\n{old}\n# END CIPHERA\n")
    );
}

#[test]
fn empty_key_list_removes_the_block() {
    let key = ed25519();
    let existing = format!("ligne1\n# BEGIN CIPHERA\n{key}\n# END CIPHERA\nligne2\n");
    assert_eq!(
        authorized_keys_with_block(&existing, &[]),
        "ligne1\nligne2\n"
    );
    assert_eq!(authorized_keys_with_block("", &[]), "");
    // Debut sans fin : rien de l'administrateur n'est efface, seul le
    // marqueur orphelin part.
    let broken = "ligne1\n# BEGIN CIPHERA\nligne2\n";
    assert_eq!(authorized_keys_with_block(broken, &[]), "ligne1\nligne2\n");
}

// --- demandes et passages du helper --------------------------------------------

#[test]
fn unknown_field_in_request_is_rejected() {
    let t = Node::new();
    let id = Uuid::new_v4();
    let signed = t.sign_as(id, &ServerOp::Reboot);
    let good = serde_json::to_vec(&OpRequest {
        op_id: id,
        signed: signed.clone(),
    })
    .unwrap();
    assert_eq!(
        nodeop::parse_request(&good).unwrap(),
        OpRequest { op_id: id, signed }
    );
    let mut value: serde_json::Value = serde_json::from_slice(&good).unwrap();
    value["command"] = "sh".into();
    let bad = serde_json::to_vec(&value).unwrap();
    assert!(nodeop::parse_request(&bad).is_err());
    let mut value: serde_json::Value = serde_json::from_slice(&good).unwrap();
    value["signed"]["extra"] = 1.into();
    assert!(nodeop::parse_request(&serde_json::to_vec(&value).unwrap()).is_err());

    // Par le dossier des demandes : rejetee, refus rendu, rien lance.
    t.drop_request(id, &bad);
    let report = t.pass();
    assert_eq!(report.handled, Some(id));
    assert_eq!(t.runner.calls(), Vec::<Vec<String>>::new());
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
    assert_eq!(t.rejected(), 1);
    assert!(!t.paths.requests.join(format!("{id}.json")).exists());
}

#[test]
fn agent_update_refuses_a_malformed_version() {
    for bad in [
        "1.2.3",
        "v1.2",
        "v1.2.3.4",
        "v1.2.3-rc1",
        "v1..3",
        "v01.2.3 ",
        "v1.2.3\n",
        "--version",
        "v1.2.x",
        "v1234567890.0.0",
        "",
    ] {
        assert!(!nodeop::valid_version(bad), "{bad:?}");
        let t = Node::new();
        let id = t.submit(ServerOp::AgentUpdate {
            version: bad.to_string(),
        });
        t.pass();
        assert!(
            matches!(t.result(id), Some(ServerOpOutcome::Refused(_))),
            "{bad:?}"
        );
        assert!(t.runner.calls().is_empty(), "{bad:?}");
    }
    assert!(nodeop::valid_version("v0.2.0"));
    assert!(nodeop::valid_version("v10.20.30"));

    // Version valide : demande root pour l'updater du noeud, appliquee par
    // ciphera-updater.service (son bac a sable), jamais en root complet.
    let t = Node::new();
    let request = t.paths.updater_state.join(nodeop::NODE_UPDATE_REQUEST);
    let seen = std::sync::Arc::new(Mutex::new(None));
    let seen_in = seen.clone();
    let req_in = request.clone();
    // L'updater (simule) lit puis consomme la demande.
    t.runner.on_run(move |_| {
        *seen_in.lock().unwrap() = Some(std::fs::read_to_string(&req_in).ok());
        let _ = std::fs::remove_file(&req_in);
    });
    let id = t.submit(ServerOp::AgentUpdate {
        version: "v0.2.0".into(),
    });
    t.pass();
    assert_done(t.result(id));
    assert_eq!(
        t.runner.calls(),
        vec![vec![
            "/usr/bin/systemctl".to_string(),
            "start".into(),
            "ciphera-updater.service".into()
        ]]
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(Some("v0.2.0\n".to_string())),
        "demande deposee avant le demarrage de l'updater"
    );
    assert!(!request.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&t.paths.updater_state)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "dossier de l'updater ouvert");
    }

    // Demande non lue par l'updater (sortie 0 sans rien faire) : echec,
    // demande retiree.
    let t = Node::new();
    let id = t.submit(ServerOp::AgentUpdate {
        version: "v0.2.0".into(),
    });
    t.pass();
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Failed(_))));
    assert!(
        !t.paths
            .updater_state
            .join(nodeop::NODE_UPDATE_REQUEST)
            .exists()
    );

    // Dossier d'etat de l'updater absent : rien n'est lance.
    let t = Node::new();
    std::fs::remove_dir_all(&t.paths.updater_state).unwrap();
    let id = t.submit(ServerOp::AgentUpdate {
        version: "v0.2.0".into(),
    });
    t.pass();
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Failed(_))));
    assert!(t.runner.calls().is_empty());
}

#[test]
fn node_op_refuses_to_run_as_non_root() {
    if shared::owner::running_as_root() {
        return; // jamais lance en root (CI : compte ordinaire)
    }
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let code = nodeop::cli_main(&args(&["ciphera-agent", "node-op"]));
    assert!(matches!(code, Some(c) if c != 0), "{code:?}");
    assert_eq!(nodeop::cli_main(&args(&["ciphera-agent"])), None);
    assert_eq!(nodeop::cli_main(&args(&["ciphera-agent", "join"])), None);
    // Argument en trop : refus aussi.
    let code = nodeop::cli_main(&args(&["ciphera-agent", "node-op", "--x"]));
    assert!(matches!(code, Some(c) if c != 0));
}

#[test]
fn result_is_returned_to_the_control_plane() {
    let t = Node::new();
    let id = t.submit(ServerOp::Reboot);
    assert!(t.paths.requests.join(format!("{id}.json")).exists());
    let report = t.pass();
    assert_eq!(report.handled, Some(id));
    assert!(!report.remaining);
    // Le redemarrage n'est lance qu'apres l'ecriture de `Done`.
    assert_eq!(
        t.runner.calls(),
        vec![vec!["/usr/bin/systemctl".to_string(), "reboot".into()]]
    );
    assert_eq!(t.runner.results_seen(), vec![true]);
    assert_eq!(nodeop::ready_results_in(&t.paths), vec![id]);
    assert_done(t.take(id));
    // Pris une fois : accuse depose, plus rendu ensuite.
    assert!(nodeop::ready_results_in(&t.paths).is_empty());
    // Le passage suivant efface le resultat accuse.
    let report = t.pass();
    assert_eq!(report.handled, None);
    assert!(!t.paths.results.join(format!("{id}.json")).exists());
    assert!(t.take(id).is_none());
}

#[test]
fn one_request_per_pass() {
    let t = Node::new();
    let a = t.submit(ServerOp::SetSshKeys { keys: vec![] });
    let b = t.submit(ServerOp::SetSshKeys { keys: vec![] });
    let first = t.pass();
    assert!(first.handled == Some(a) || first.handled == Some(b));
    assert!(first.remaining);
    let second = t.pass();
    assert!(second.handled.is_some() && second.handled != first.handled);
    assert!(!second.remaining);
    assert!(nodeop::MIN_PASS_INTERVAL >= Duration::from_secs(5));
}

#[test]
fn request_for_another_op_id_is_rejected() {
    let t = Node::new();
    let id = Uuid::new_v4();
    let other = Uuid::new_v4();
    t.drop_request(id, &t.request_json(other));
    t.pass();
    assert!(t.runner.calls().is_empty());
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
    assert!(t.result(other).is_none());
    // Enveloppe d'un autre ordre sous le bon `op_id` de la demande.
    let id = Uuid::new_v4();
    let request = OpRequest {
        op_id: id,
        signed: t.sign_as(Uuid::new_v4(), &ServerOp::Reboot),
    };
    t.drop_request(id, &serde_json::to_vec(&request).unwrap());
    t.pass();
    assert!(t.runner.calls().is_empty());
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
    // Nom qui n'est pas un identifiant : retire du dossier (le .path ne
    // tourne pas en boucle), sans resultat.
    std::fs::write(t.paths.requests.join("../../etc.json"), b"{}").ok();
    std::fs::write(t.paths.requests.join("pas-un-uuid.json"), b"{}").unwrap();
    t.pass();
    assert!(!t.paths.requests.join("pas-un-uuid.json").exists());
    assert!(t.runner.calls().is_empty());
}

#[test]
fn oversized_request_is_rejected() {
    let t = Node::new();
    let id = Uuid::new_v4();
    let mut big = t.request_json(id);
    big.resize(nodeop::MAX_REQUEST_BYTES as usize + 1, b' ');
    t.drop_request(id, &big);
    t.pass();
    assert!(t.runner.calls().is_empty());
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
    assert_eq!(t.rejected(), 1);
}

#[test]
fn server_without_the_root_node_marker_refuses_every_op() {
    let t = Node::new();
    std::fs::remove_file(&t.paths.role).unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    match t.result(id) {
        Some(ServerOpOutcome::Refused(m)) => {
            assert!(m.contains("serveur distant"), "message inattendu")
        }
        other => panic!("{}", variant(&other)),
    }
    assert!(t.runner.calls().is_empty());
    // Marqueur d'une autre forme : refus aussi.
    std::fs::write(&t.paths.role, "control\n").unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
    assert!(t.runner.calls().is_empty());
}

#[test]
fn root_password_never_on_disk_nor_in_logs() {
    let t = Node::new();
    let id = t.submit(ServerOp::ResetRootPassword);
    let (outcome, report) = std::thread::scope(|s| {
        let pass = s.spawn(|| t.pass());
        // L'agent attend son resultat pendant que le helper attend l'accuse.
        let mut got = None;
        for _ in 0..500 {
            if let Some(o) = t.take(id) {
                got = Some(o);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        (got, pass.join().unwrap())
    });
    let password = match outcome {
        Some(ServerOpOutcome::RootPassword(p)) => p,
        other => panic!("{}", variant(&other)),
    };
    assert_eq!(password.len(), nodeop::PASSWORD_LEN);
    assert!(
        password
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    // Applique par chpasswd sur l'entree standard, jamais en argument.
    let stdin = t.runner.stdin();
    // Sans afficher l'entree (mot de passe) en cas d'echec.
    assert!(
        stdin == vec![format!("root:{}\n", password.as_str())],
        "entree de chpasswd inattendue"
    );
    let calls = t.runner.inner();
    assert_eq!(calls, vec![vec!["/usr/sbin/chpasswd".to_string()]]);
    assert!(!format!("{:?}", t.runner.calls()).contains(password.as_str()));
    // Ni dans un fichier restant (demandes, resultats, rejets, secrets), ni
    // dans le journal du passage.
    assert!(
        !tree_contains(&t.root, password.as_bytes()),
        "mot de passe reste sur le disque"
    );
    assert!(!report.log.join("\n").contains(password.as_str()));
    // Le fichier de resultat (dossier sous /var/lib) ne l'a jamais porte :
    // il n'annonce que le passage par /run.
    let stored =
        std::fs::read_to_string(t.paths.results.join(format!("{id}.json"))).unwrap_or_default();
    assert!(!stored.contains(password.as_str()));
    // Deux mots de passe successifs differents.
    let id2 = t.submit(ServerOp::ResetRootPassword);
    let second = std::thread::scope(|s| {
        let pass = s.spawn(|| t.pass());
        let mut got = None;
        for _ in 0..500 {
            if let Some(o) = t.take(id2) {
                got = Some(o);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        pass.join().unwrap();
        got
    });
    match second {
        Some(ServerOpOutcome::RootPassword(p)) => {
            assert!(
                p.as_str() != password.as_str(),
                "meme mot de passe rendu deux fois"
            )
        }
        other => panic!("{}", variant(&other)),
    }
}

#[test]
fn root_password_not_taken_in_time_is_erased_and_reported_failed() {
    let t = Node::new();
    let id = t.submit(ServerOp::ResetRootPassword);
    t.pass();
    let stdin = t.runner.stdin();
    let password = stdin[0]
        .trim_end()
        .strip_prefix("root:")
        .unwrap()
        .to_string();
    assert!(!tree_contains(&t.root, password.as_bytes()));
    assert!(matches!(t.take(id), Some(ServerOpOutcome::Failed(_))));
}

#[test]
fn failed_command_reports_failure_without_secret() {
    let t = Node::new();
    t.runner.fail_with("chpasswd : code 1");
    let id = t.submit(ServerOp::ResetRootPassword);
    t.pass();
    match t.take(id) {
        Some(ServerOpOutcome::Failed(m)) => assert!(m.contains("code 1"), "message inattendu"),
        other => panic!("{}", variant(&other)),
    }
    let password = t.runner.stdin()[0].trim_end()["root:".len()..].to_string();
    assert!(!tree_contains(&t.root, password.as_bytes()));
}

#[test]
fn os_release_is_parsed_strictly() {
    let pm = |t: &str| nodeop::package_manager(t);
    assert_eq!(
        pm("ID=debian\nVERSION_ID=\"12\"\n"),
        Ok(PackageManager::Apt)
    );
    assert_eq!(
        pm("NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\n"),
        Ok(PackageManager::Apt)
    );
    assert_eq!(
        pm("# commentaire\n\nID=\"fedora\"\n"),
        Ok(PackageManager::Dnf)
    );
    assert_eq!(pm("ID='fedora'\n"), Ok(PackageManager::Dnf));
    // Distribution inconnue (meme derivee de Debian) : refus clair.
    for text in [
        "ID=arch\n",
        "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n",
        "NAME=x\n",
    ] {
        let e = pm(text).unwrap_err();
        assert!(e.contains("Debian, Ubuntu ou Fedora"), "{text:?} : {e}");
    }
    // Lecture stricte : ligne sans `=`, guillemet non ferme, ID en double,
    // caracteres inattendus.
    for text in [
        "ID=debian\nnimporte quoi\n",
        "ID=\"debian\n",
        "ID=debian\nID=fedora\n",
        "ID=deb ian\n",
        "ID=debian;reboot\n",
        "id=debian\n",
        "ID=\"debian\"x\n",
    ] {
        assert!(pm(text).is_err(), "{text:?}");
    }
}

#[test]
fn system_update_runs_the_distribution_package_manager() {
    let t = Node::new();
    std::fs::write(&t.paths.os_release, "ID=debian\n").unwrap();
    let id = t.submit(ServerOp::SystemUpdate);
    t.pass();
    assert_done(t.result(id));
    let calls = t.runner.inner();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], ["/usr/bin/apt-get", "update"]);
    assert_eq!(calls[1][0], "/usr/bin/apt-get");
    assert!(calls[1].contains(&"-y".to_string()));
    assert!(calls[1].contains(&"upgrade".to_string()));
    // Delai de 30 min au plus, porte aussi par l'unite transitoire.
    for c in t.runner.timeouts() {
        assert!(c <= Duration::from_secs(30 * 60) && c > Duration::ZERO);
    }
    assert!(t.runner.calls().iter().all(|c| {
        c[0] == "/usr/bin/systemd-run"
            && c.iter().any(|a| {
                a.strip_prefix("--property=RuntimeMaxSec=")
                    .and_then(|s| s.parse::<u64>().ok())
                    .is_some_and(|s| (1..=1800).contains(&s))
            })
    }));

    let t = Node::new();
    std::fs::write(&t.paths.os_release, "ID=fedora\n").unwrap();
    t.submit(ServerOp::SystemUpdate);
    t.pass();
    assert_eq!(t.runner.inner(), vec![["/usr/bin/dnf", "-y", "upgrade"]]);

    let t = Node::new();
    std::fs::write(&t.paths.os_release, "ID=arch\n").unwrap();
    let id = t.submit(ServerOp::SystemUpdate);
    t.pass();
    assert!(t.runner.calls().is_empty());
    match t.result(id) {
        Some(ServerOpOutcome::Refused(m)) => assert!(m.contains("Debian, Ubuntu ou Fedora")),
        other => panic!("{}", variant(&other)),
    }
}

#[test]
fn ssh_keys_are_written_in_the_ciphera_block() {
    let t = Node::new();
    let file = t.paths.ssh_dir.join("authorized_keys");
    std::fs::create_dir_all(&t.paths.ssh_dir).unwrap();
    std::fs::write(&file, "ssh-ed25519 AAAAadmin admin\n").unwrap();
    let key = ed25519();
    let id = t.submit(ServerOp::SetSshKeys {
        keys: vec![key.clone()],
    });
    t.pass();
    assert_done(t.result(id));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("ssh-ed25519 AAAAadmin admin\n# BEGIN CIPHERA\n{key}\n# END CIPHERA\n")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&t.paths.ssh_dir), 0o700);
    }
    assert!(t.runner.calls().is_empty());

    // Une cle refusee : rien n'est ecrit.
    let id = t.submit(ServerOp::SetSshKeys {
        keys: vec![key.clone(), format!("command=\"x\" {key}")],
    });
    t.pass();
    match t.result(id) {
        Some(ServerOpOutcome::Refused(m)) => assert!(m.contains('2'), "message inattendu"),
        other => panic!("{}", variant(&other)),
    }
    assert!(std::fs::read_to_string(&file).unwrap().contains(&key));

    // /root/.ssh absent : cree en 0700.
    let t = Node::new();
    let id = t.submit(ServerOp::SetSshKeys { keys: vec![key] });
    t.pass();
    assert_done(t.result(id));
    assert!(t.paths.ssh_dir.join("authorized_keys").is_file());
}

#[test]
fn outcome_detail_is_bounded_on_a_char_boundary() {
    let long = "é".repeat(proto::MAX_OUTCOME_TEXT);
    let cut = nodeop::truncate_detail(&long);
    assert!(cut.len() <= proto::MAX_OUTCOME_TEXT);
    assert!(cut.is_char_boundary(cut.len()));
    assert_eq!(nodeop::truncate_detail("court"), "court");
}

#[cfg(unix)]
#[test]
fn symlinked_request_is_rejected() {
    let t = Node::new();
    let id = Uuid::new_v4();
    let target = t.root.join("ailleurs.json");
    std::fs::write(&target, t.request_json(id)).unwrap();
    // Dossier des demandes cree par l'agent (submit_in), absent ici.
    std::fs::create_dir_all(&t.paths.requests).unwrap();
    std::os::unix::fs::symlink(&target, t.paths.requests.join(format!("{id}.json"))).unwrap();
    t.pass();
    assert!(t.runner.calls().is_empty());
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
    // La cible n'a pas bouge.
    assert!(target.is_file());
}

#[cfg(unix)]
#[test]
fn request_of_another_owner_or_mode_is_rejected() {
    // Proprietaire attendu different de celui du fichier.
    let mut t = Node::new();
    t.paths.agent_uid = t.paths.agent_uid.wrapping_add(1);
    // Dossier des demandes au proprietaire attendu exige aussi : rien n'est
    // traite.
    let id = Uuid::new_v4();
    t.drop_request(id, &t.request_json(id));
    let report = t.pass();
    assert!(t.runner.calls().is_empty());
    assert!(
        report.log.iter().any(|l| l.contains("proprietaire")),
        "{:?}",
        report.log
    );

    // Fichier inscriptible par le groupe : refuse.
    use std::os::unix::fs::PermissionsExt;
    let t = Node::new();
    let id = Uuid::new_v4();
    let path = t.drop_request(id, &t.request_json(id));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).unwrap();
    t.pass();
    assert!(t.runner.calls().is_empty());
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
}

#[cfg(unix)]
#[test]
fn symlinked_authorized_keys_is_refused() {
    let t = Node::new();
    std::fs::create_dir_all(&t.paths.ssh_dir).unwrap();
    let target = t.root.join("cible");
    std::fs::write(&target, "intact\n").unwrap();
    std::os::unix::fs::symlink(&target, t.paths.ssh_dir.join("authorized_keys")).unwrap();
    let id = t.submit(ServerOp::SetSshKeys {
        keys: vec![ed25519()],
    });
    t.pass();
    assert!(matches!(
        t.result(id),
        Some(ServerOpOutcome::Refused(_)) | Some(ServerOpOutcome::Failed(_))
    ));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "intact\n");
}

#[cfg(unix)]
#[test]
fn results_directory_planted_by_the_agent_is_refused() {
    // Dossier des resultats remplace par un lien vers un dossier de l'agent :
    // root n'y ecrit pas.
    let t = Node::new();
    let elsewhere = t.root.join("piege");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let _ = std::fs::remove_dir_all(&t.paths.results);
    // Dossier parent (/var/lib/ciphera-agent) a creer avant le lien.
    std::fs::create_dir_all(t.paths.results.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &t.paths.results).unwrap();
    let id = t.submit(ServerOp::SetSshKeys { keys: vec![] });
    let report = t.pass();
    assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    assert!(
        report.log.iter().any(|l| l.contains("resultats")),
        "{:?}",
        report.log
    );
    let _ = id;
}

/// Le .path surveille le dossier ou l'agent depose (une seule source), et
/// l'unite lance ce mode.
#[test]
fn units_watch_the_requests_directory() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/systemd");
    let path = std::fs::read_to_string(dir.join("ciphera-nodeop.path")).unwrap();
    assert!(
        path.lines()
            .any(|l| l == format!("PathExistsGlob={}/*.json", nodeop::REQUESTS_DIR)),
        "{path}"
    );
    let service = std::fs::read_to_string(dir.join("ciphera-nodeop.service")).unwrap();
    assert!(
        service
            .lines()
            .any(|l| l == "ExecStart=/usr/local/bin/ciphera-agent node-op")
    );
    for d in [
        nodeop::REQUESTS_DIR,
        nodeop::RESULTS_DIR,
        nodeop::REJECTS_DIR,
    ] {
        assert!(d.starts_with("/var/lib/ciphera-agent/"), "{d}");
    }
    // Le mot de passe en transit : sur /run (tmpfs), jamais sous /var/lib.
    assert!(nodeop::SECRETS_DIR.starts_with("/run/ciphera-agent/"));
}

// --- tour de correction 1 --------------------------------------------------------

/// I1 : seule la cible standard du lien `/etc/os-release` est suivie.
#[test]
fn only_the_standard_os_release_link_is_followed() {
    for ok in ["../usr/lib/os-release", "/usr/lib/os-release"] {
        assert!(nodeop::os_release_link_is_standard(Path::new(ok)), "{ok}");
    }
    for bad in [
        "/tmp/os-release",
        "../../usr/lib/os-release",
        "/usr/lib/os-release/../../tmp/x",
        "usr/lib/os-release",
        "/var/lib/ciphera-agent/os-release",
        "",
    ] {
        assert!(
            !nodeop::os_release_link_is_standard(Path::new(bad)),
            "{bad}"
        );
    }
}

/// I1 : `/etc/os-release` absent : `/usr/lib/os-release` (os-release(5)).
#[test]
fn missing_etc_os_release_falls_back_to_usr_lib() {
    let t = Node::new();
    std::fs::remove_file(&t.paths.os_release).unwrap();
    std::fs::create_dir_all(t.paths.usr_os_release.parent().unwrap()).unwrap();
    std::fs::write(&t.paths.usr_os_release, "ID=fedora\n").unwrap();
    let id = t.submit(ServerOp::SystemUpdate);
    t.pass();
    assert_done(t.result(id));
    assert_eq!(t.runner.inner(), vec![["/usr/bin/dnf", "-y", "upgrade"]]);
}

/// I1 : Debian, Ubuntu, Fedora : `/etc/os-release` -> `../usr/lib/os-release`.
/// Tout autre lien est refuse (jamais suivi vers un fichier de l'agent).
#[cfg(unix)]
#[test]
fn symlinked_os_release_is_read_from_usr_lib_only() {
    let t = Node::new();
    std::fs::remove_file(&t.paths.os_release).unwrap();
    std::fs::create_dir_all(t.paths.usr_os_release.parent().unwrap()).unwrap();
    std::fs::write(&t.paths.usr_os_release, "ID=debian\n").unwrap();
    std::os::unix::fs::symlink("../usr/lib/os-release", &t.paths.os_release).unwrap();
    let id = t.submit(ServerOp::SystemUpdate);
    t.pass();
    assert_done(t.result(id));
    assert_eq!(t.runner.inner()[0], ["/usr/bin/apt-get", "update"]);

    let t = Node::new();
    std::fs::remove_file(&t.paths.os_release).unwrap();
    let planted = t.root.join("planted-os-release");
    std::fs::write(&planted, "ID=debian\n").unwrap();
    std::os::unix::fs::symlink(&planted, &t.paths.os_release).unwrap();
    let id = t.submit(ServerOp::SystemUpdate);
    t.pass();
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
    assert!(t.runner.calls().is_empty());
}

/// I4 : demande a plusieurs liens durs : rejetee, l'autre lien intact.
#[cfg(unix)]
#[test]
fn hardlinked_request_is_rejected() {
    let t = Node::new();
    let id = Uuid::new_v4();
    let json = t.request_json(id);
    let path = t.drop_request(id, &json);
    let other = t.root.join("autre-lien");
    std::fs::hard_link(&path, &other).unwrap();
    t.pass();
    assert!(t.runner.calls().is_empty());
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
    assert_eq!(std::fs::read(&other).unwrap(), json);
}

/// I4 : dossier des resultats remplace pendant une commande (apres son
/// epinglage) : le resultat va dans le dossier epingle, jamais dans le
/// remplacant.
#[cfg(unix)]
#[test]
fn results_directory_replaced_after_pinning_is_not_followed() {
    let t = Node::new();
    let results = t.paths.results.clone();
    let moved = t.root.join("resultats-deplaces");
    let (r, m) = (results.clone(), moved.clone());
    // Une seule fois (premiere commande de la mise a jour).
    let done = std::sync::atomic::AtomicBool::new(false);
    t.runner.on_run(move |_| {
        if !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
            std::fs::rename(&r, &m).unwrap();
            std::fs::create_dir(&r).unwrap();
        }
    });
    let id = t.submit(ServerOp::SystemUpdate);
    t.pass();
    assert!(moved.join(format!("{id}.json")).is_file());
    assert!(!results.join(format!("{id}.json")).exists());
}

/// M1 : remise du mot de passe impossible (dossier /run absent) : le mot
/// de passe root n'est pas change.
#[test]
fn root_password_unchanged_when_it_cannot_be_handed_over() {
    let t = Node::new();
    std::fs::remove_dir_all(t.paths.secrets.parent().unwrap()).unwrap();
    let id = t.submit(ServerOp::ResetRootPassword);
    t.pass();
    assert!(t.runner.calls().is_empty(), "chpasswd lance");
    match t.result(id) {
        Some(ServerOpOutcome::Failed(m)) => assert!(m.contains("inchangé"), "message inattendu"),
        other => panic!("{}", variant(&other)),
    }
}

/// I4/M1 : dossier des secrets deja present et ouvert aux autres : refuse,
/// mot de passe inchange.
#[cfg(unix)]
#[test]
fn open_secrets_directory_is_refused_before_chpasswd() {
    use std::os::unix::fs::PermissionsExt;
    let t = Node::new();
    std::fs::create_dir_all(&t.paths.secrets).unwrap();
    std::fs::set_permissions(&t.paths.secrets, std::fs::Permissions::from_mode(0o777)).unwrap();
    let id = t.submit(ServerOp::ResetRootPassword);
    t.pass();
    assert!(t.runner.calls().is_empty(), "chpasswd lance");
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Failed(_))));
}

/// M1 : chpasswd en echec : le fichier de remise prepare est retire.
#[test]
fn prepared_handoff_is_removed_when_chpasswd_fails() {
    let t = Node::new();
    t.runner.fail_with("chpasswd : code 1");
    t.submit(ServerOp::ResetRootPassword);
    t.pass();
    let left = std::fs::read_dir(&t.paths.secrets)
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(left, 0);
}

/// M5 : unites transitoires nommees d'apres l'action (arret par systemctl
/// stop au delai), avec un delai d'arret.
#[test]
fn transient_units_are_named_after_the_op() {
    let t = Node::new();
    let id = t.submit(ServerOp::SystemUpdate);
    t.pass();
    let units = t.runner.units();
    assert_eq!(
        units,
        vec![
            Some(format!("ciphera-nodeop-{id}-1.service")),
            Some(format!("ciphera-nodeop-{id}-2.service"))
        ]
    );
    for (call, unit) in t.runner.calls().iter().zip(&units) {
        let unit = unit.as_deref().unwrap();
        assert!(call.contains(&format!("--unit={unit}")), "{call:?}");
        assert!(
            call.iter()
                .any(|a| a.starts_with("--property=TimeoutStopSec=")),
            "{call:?}"
        );
    }
    let t = Node::new();
    t.runner.fail_with("x");
    let id = t.submit(ServerOp::ResetRootPassword);
    t.pass();
    assert_eq!(
        t.runner.units(),
        vec![Some(format!("ciphera-nodeop-{id}-pw.service"))]
    );
}

/// M3 : noms invalides rejetes quelques-uns par passage (le .path relance
/// le passage, 5 s plus tard).
#[test]
fn bad_names_are_rejected_a_few_per_pass() {
    let t = Node::new();
    std::fs::create_dir_all(&t.paths.requests).unwrap();
    for n in 0..20 {
        std::fs::write(t.paths.requests.join(format!("x{n}.json")), b"{}").unwrap();
    }
    let report = t.pass();
    assert_eq!(report.rejected, nodeop::MAX_REJECTS_PER_PASS);
    assert!(report.remaining);
    assert_eq!(t.rejected(), nodeop::MAX_REJECTS_PER_PASS);
    let left = std::fs::read_dir(&t.paths.requests).unwrap().count();
    assert_eq!(left, 20 - nodeop::MAX_REJECTS_PER_PASS);
}

/// M3 : un dossier `x.json` part aux rejets, et les rejets (dossiers
/// compris) sont purges par nombre et par age.
#[test]
fn rejects_are_purged_by_count_and_age_directories_included() {
    let t = Node::new();
    std::fs::create_dir_all(&t.paths.rejects).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // Tres ancien : retire meme sous la limite de nombre.
    let ancient = t.paths.rejects.join("000000000001-ancien");
    std::fs::create_dir_all(ancient.join("dedans")).unwrap();
    std::fs::create_dir_all(t.paths.requests.join("dossier.json/sous")).unwrap();
    t.pass();
    assert!(!ancient.exists(), "rejet ancien garde");
    assert!(!t.paths.requests.join("dossier.json").exists());
    // Au-dela du nombre : les plus anciens partent, dossiers compris.
    for n in 0..60u64 {
        let p = t
            .paths
            .rejects
            .join(format!("{:012}-{n:02}", now - 100 + n));
        if n % 2 == 0 {
            std::fs::create_dir_all(p.join("d")).unwrap();
        } else {
            std::fs::write(p, b"x").unwrap();
        }
    }
    t.pass();
    assert!(t.rejected() <= 50, "{}", t.rejected());
}

/// M3 : nom non UTF-8 en `.json` : rejete (sinon le .path tourne en boucle).
#[cfg(unix)]
#[test]
fn non_utf8_request_name_is_rejected() {
    use std::os::unix::ffi::OsStrExt;
    let t = Node::new();
    std::fs::create_dir_all(&t.paths.requests).unwrap();
    let name = std::ffi::OsStr::from_bytes(b"\xff\xfe.json");
    std::fs::write(t.paths.requests.join(name), b"{}").unwrap();
    let report = t.pass();
    assert_eq!(report.rejected, 1);
    assert_eq!(std::fs::read_dir(&t.paths.requests).unwrap().count(), 0);
}

/// M4 : uninstall.sh retire le bloc exactement comme
/// `authorized_keys_with_block(_, &[])` (meme fonction awk, memes cas).
#[cfg(unix)]
#[test]
fn uninstall_strips_the_block_like_the_helper() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../install/uninstall.sh");
    let text = std::fs::read_to_string(&script).unwrap();
    let start = text
        .find("strip_ciphera_block() {")
        .expect("fonction absente");
    let end = start + text[start..].find("\n}\n").unwrap() + 3;
    let function = &text[start..end];
    let key = ed25519();
    for case in ssh_block_cases(&key) {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{function}\nstrip_ciphera_block"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin.take().unwrap().write_all(case.as_bytes())?;
                c.wait_with_output()
            })
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            authorized_keys_with_block(&case, &[]),
            "{case:?}"
        );
    }
}

/// Cas communs au helper et a uninstall.sh (aussi dans
/// install/tests/ssh-block.sh).
#[cfg(unix)]
fn ssh_block_cases(key: &str) -> Vec<String> {
    vec![
        format!("a\n# BEGIN CIPHERA\n{key}\n# END CIPHERA\nb\n"),
        // Fin avant le debut, puis debut jamais ferme : rien de
        // l'administrateur n'est retire.
        "# END CIPHERA\nadmin1\n# BEGIN CIPHERA\nadmin2\nadmin3\n".into(),
        // CRLF.
        format!("a\r\n# BEGIN CIPHERA\r\n{key}\r\n# END CIPHERA\r\nb\r\n"),
        // Deux blocs, debut imbrique.
        "# BEGIN CIPHERA\nk1\n# END CIPHERA\nx\n# BEGIN CIPHERA\n# BEGIN CIPHERA\nk2\n# END CIPHERA\ny\n"
            .into(),
        // Debut jamais ferme, second debut.
        "x\n# BEGIN CIPHERA\ny\n# BEGIN CIPHERA\nz\n".into(),
        // Marqueurs avec espaces : lignes ordinaires.
        " # BEGIN CIPHERA\nk\n# END CIPHERA \n".into(),
        "sans bloc\n".into(),
        String::new(),
    ]
}

// --- tour de correction 2 : ordres signes (I2) -----------------------------------

/// Nom de la variante seulement : un resultat n'est jamais formate en entier
/// (`RootPassword` porte le mot de passe).
fn variant(outcome: &Option<ServerOpOutcome>) -> &'static str {
    match outcome {
        None => "aucun resultat",
        Some(ServerOpOutcome::Done) => "Done",
        Some(ServerOpOutcome::Refused(_)) => "Refused",
        Some(ServerOpOutcome::Failed(_)) => "Failed",
        Some(ServerOpOutcome::RootPassword(_)) => "RootPassword",
    }
}

/// `Done` attendu, sans formater un autre resultat.
fn assert_done(outcome: Option<ServerOpOutcome>) {
    assert!(
        matches!(outcome, Some(ServerOpOutcome::Done)),
        "Done attendu : {}",
        variant(&outcome)
    );
}

/// Echec avec ce texte, et rien n'a ete lance.
fn assert_failed_without_run(t: &Node, id: Uuid, needle: &str) {
    match t.result(id) {
        Some(ServerOpOutcome::Failed(m)) => {
            assert!(m.contains(needle), "{needle:?} absent du message")
        }
        other => panic!("{needle:?} : {}", variant(&other)),
    }
    assert!(t.runner.calls().is_empty(), "{needle:?} : commande lancee");
}

/// Refus avec ce texte (decision de politique, pas une panne), et rien n'a
/// ete lance.
fn assert_refused_without_run(t: &Node, id: Uuid, needle: &str) {
    match t.result(id) {
        Some(ServerOpOutcome::Refused(m)) => {
            assert!(m.contains(needle), "{needle:?} absent du message")
        }
        other => panic!("{needle:?} : {}", variant(&other)),
    }
    assert!(t.runner.calls().is_empty(), "{needle:?} : commande lancee");
}

/// Ordres forges : non signe, autre cle, autre serveur, expire, echeance
/// trop lointaine, modifie apres signature. Aucun n'est execute.
#[test]
fn forged_orders_are_refused_and_never_run() {
    let t = Node::new();
    let op = ServerOp::Reboot;
    let (other_key, _) = SigningKey::generate().unwrap();
    let mut cases: Vec<(SignedOp, &str)> = Vec::new();
    // Non signe.
    let mut unsigned = t.sign_as(Uuid::new_v4(), &op);
    unsigned.signature.clear();
    cases.push((unsigned, "signature invalide"));
    // Autre cle.
    cases.push((
        sign_with(&other_key, Uuid::new_v4(), t.server, now() + 60, &op),
        "signature invalide",
    ));
    // Autre serveur (bonne cle).
    cases.push((
        sign_with(&t.key, Uuid::new_v4(), Uuid::new_v4(), now() + 60, &op),
        "autre serveur",
    ));
    // Expire.
    cases.push((
        sign_with(&t.key, Uuid::new_v4(), t.server, now() - 60, &op),
        "expiré",
    ));
    // Echeance trop lointaine.
    cases.push((
        sign_with(&t.key, Uuid::new_v4(), t.server, now() + 24 * 3600, &op),
        "trop lointaine",
    ));
    // Modifie apres signature : action remplacee (cles SSH -> redemarrage).
    let mut modified = t.sign_as(
        Uuid::new_v4(),
        &ServerOp::SetSshKeys {
            keys: vec![ed25519()],
        },
    );
    modified.op = proto::encode_server_op(&ServerOp::Reboot).unwrap();
    cases.push((modified, "signature invalide"));
    // Echeance repoussee apres signature.
    let mut extended = t.sign_as(Uuid::new_v4(), &op);
    extended.not_after += 1;
    cases.push((extended, "signature invalide"));
    for (signed, needle) in cases {
        let id = signed.op_id;
        t.submit_signed(&signed);
        t.pass();
        assert_failed_without_run(&t, id, needle);
    }
}

/// Rejeu : un ordre n'est execute qu'une fois. Rejoue pendant que son
/// resultat attend l'agent, ce resultat reste ; rejoue ensuite : echec.
#[test]
fn replayed_order_is_refused_and_runs_once() {
    let t = Node::new();
    let signed = t.sign_as(Uuid::new_v4(), &ServerOp::Reboot);
    let id = signed.op_id;
    t.submit_signed(&signed);
    t.pass();
    assert_eq!(t.runner.calls().len(), 1);
    // Rejoue avant lecture du resultat : rien de relance, resultat garde.
    t.submit_signed(&signed);
    t.pass();
    assert_eq!(t.runner.calls().len(), 1, "ordre rejoue execute");
    assert_done(t.take(id));
    // Rejoue apres : echec explicite, toujours rien de relance.
    t.pass();
    t.submit_signed(&signed);
    t.pass();
    match t.result(id) {
        Some(ServerOpOutcome::Failed(m)) => assert!(m.contains("rejeu"), "message inattendu"),
        other => panic!("{}", variant(&other)),
    }
    assert_eq!(t.runner.calls().len(), 1, "ordre rejoue execute");
}

/// Noeud enrole sans cle (panneau anterieur) : tout est refuse, message
/// clair.
#[test]
fn node_without_ops_key_refuses_every_op() {
    let t = Node::new();
    std::fs::remove_file(t.paths.trust.join(nodeop::OPS_PUB_FILE)).unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_failed_without_run(&t, id, "sans clé de signature");

    let t = Node::new();
    std::fs::remove_dir_all(&t.paths.trust).unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_failed_without_run(&t, id, "sans clé de signature");
}

/// Cle ou identifiant malformes : refus.
#[test]
fn malformed_trust_files_refuse_every_op() {
    let t = Node::new();
    std::fs::write(t.paths.trust.join(nodeop::OPS_PUB_FILE), "ed25519 AAAA\n").unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_failed_without_run(&t, id, "malformé");

    let t = Node::new();
    std::fs::write(t.paths.trust.join(nodeop::SERVER_ID_FILE), "pas-un-uuid\n").unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_failed_without_run(&t, id, "malformé");
}

/// Fichier de confiance a un autre compte que root, ou modifiable par
/// d'autres : refuse.
#[test]
fn trust_files_must_be_root_owned_and_not_writable_by_others() {
    assert_eq!(nodeop::check_root_file(0, 0o100644, 0), Ok(()));
    assert_eq!(nodeop::check_root_file(0, 0o100600, 0), Ok(()));
    assert!(nodeop::check_root_file(1000, 0o100644, 0).is_err());
    assert!(nodeop::check_root_file(0, 0o100664, 0).is_err());
    assert!(nodeop::check_root_file(0, 0o100646, 0).is_err());
}

#[cfg(unix)]
#[test]
fn writable_or_symlinked_ops_key_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let t = Node::new();
    let file = t.paths.trust.join(nodeop::OPS_PUB_FILE);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_failed_without_run(&t, id, "modifiable par d'autres");

    // Lien vers une cle « de l'agent » : jamais suivi.
    let t = Node::new();
    let file = t.paths.trust.join(nodeop::OPS_PUB_FILE);
    let planted = t.root.join("cle-de-l-agent.pub");
    std::fs::rename(&file, &planted).unwrap();
    std::os::unix::fs::symlink(&planted, &file).unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_failed_without_run(&t, id, "lien symbolique");

    // Dossier de confiance remplace par un lien : refuse.
    let t = Node::new();
    let moved = t.root.join("confiance-deplacee");
    std::fs::rename(&t.paths.trust, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &t.paths.trust).unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_failed_without_run(&t, id, "refusé");
}

/// Dossier de confiance ecrit par `join` : 0755, fichiers 0644, sans
/// suivre de lien.
#[cfg(unix)]
#[test]
fn trust_is_written_root_only_without_following_links() {
    use std::os::unix::fs::PermissionsExt;
    let t = Node::new();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&t.paths.trust), 0o755);
    assert_eq!(mode(&t.paths.trust.join(nodeop::OPS_PUB_FILE)), 0o644);
    assert_eq!(mode(&t.paths.trust.join(nodeop::SERVER_ID_FILE)), 0o644);
    let target = t.root.join("cible");
    std::fs::create_dir_all(&target).unwrap();
    let link = t.root.join("lien");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(nodeop::write_trust(&link, &t.key.public_key(), t.server).is_err());
    assert!(std::fs::read_dir(&target).unwrap().next().is_none());
}

/// Format des ordres signes par install/tests/join.sh (Python, cle de
/// test de la RFC 8032, 7.1) : demande, octets signes et encodage de
/// l'action identiques a ceux du plan de controle.
#[test]
fn shell_test_orders_match_the_rust_format() {
    let json = r#"{"op_id": "11111111-2222-3333-4444-555555555555", "signed": {"alg": "Ed25519", "op_id": "11111111-2222-3333-4444-555555555555", "server_id": "66666666-7777-8888-9999-000000000000", "not_after": 1796731126, "op": "AgZ2MC4yLjA=", "signature": "jIqsb7TIW6aNRyDGbprfcsVWu84Ppx++3Ew9TErRcmsGyeCi3Z/RxvCs5ufPOO8oboNKLdVlPCIrUhFAU7ACBQ=="}}"#;
    let request = nodeop::parse_request(json.as_bytes()).unwrap();
    let key =
        shared::opsig::PublicKey::parse("ed25519 11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=")
            .unwrap();
    let server = Uuid::parse_str("66666666-7777-8888-9999-000000000000").unwrap();
    let bytes = shared::opsig::verify(&key, server, 1796731126 - 60, &request.signed).unwrap();
    assert_eq!(
        proto::decode_server_op(bytes).unwrap(),
        ServerOp::AgentUpdate {
            version: "v0.2.0".into()
        }
    );
    assert_eq!(
        proto::encode_server_op(&ServerOp::SetSshKeys { keys: vec![] }).unwrap(),
        [3, 0]
    );
}

// --- tour de correction 2 : politique du serveur (I3) ----------------------------

#[test]
fn policy_is_parsed_strictly() {
    assert_eq!(
        nodeop::parse_policy("# commentaire\nreboot\n\nsystem_update\nagent_update\n"),
        Ok(vec!["reboot", "system_update", "agent_update"])
    );
    assert_eq!(nodeop::parse_policy(""), Ok(vec![]));
    assert_eq!(nodeop::parse_policy("# rien\n"), Ok(vec![]));
    for bad in [
        "reboot\nreboot\n",
        "Reboot\n",
        " reboot\n",
        "reboot \n",
        "reboot\r\n",
        "tout\n",
        "reboot,system_update\n",
    ] {
        assert!(nodeop::parse_policy(bad).is_err(), "{bad:?}");
    }
    for (op, name) in [
        (ServerOp::Reboot, "reboot"),
        (ServerOp::SystemUpdate, "system_update"),
        (
            ServerOp::AgentUpdate {
                version: "v0.2.0".into(),
            },
            "agent_update",
        ),
        (ServerOp::SetSshKeys { keys: vec![] }, "set_ssh_keys"),
        (ServerOp::ResetRootPassword, "reset_root_password"),
    ] {
        assert_eq!(nodeop::policy_name(&op), name);
    }
}

/// Action absente de la politique : echec explicite, jamais executee ;
/// action listee : executee.
#[test]
fn policy_refuses_unlisted_actions() {
    let t = Node::new();
    t.policy("reboot\nsystem_update\nagent_update\n");
    let id = t.submit(ServerOp::ResetRootPassword);
    t.pass();
    assert_refused_without_run(&t, id, "refusé par la politique de ce serveur");
    let id = t.submit(ServerOp::SetSshKeys {
        keys: vec![ed25519()],
    });
    t.pass();
    assert_refused_without_run(&t, id, "refusé par la politique de ce serveur");
    assert!(!t.paths.ssh_dir.join("authorized_keys").exists());
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_done(t.take(id));
    assert_eq!(t.runner.calls().len(), 1);
}

/// Politique malformee ou vide : tout est refuse (fail closed).
#[test]
fn malformed_policy_refuses_everything() {
    for text in ["reboot\nn'importe quoi\n", "reboot\nreboot\n", "", "\u{ff}"] {
        let t = Node::new();
        t.policy(text);
        let id = t.submit(ServerOp::Reboot);
        t.pass();
        // Malformee : « illisible » ; vide : « refusé par la politique ».
        assert_refused_without_run(&t, id, "olitique");
    }
}

#[cfg(unix)]
#[test]
fn symlinked_or_writable_policy_refuses_everything() {
    use std::os::unix::fs::PermissionsExt;
    let t = Node::new();
    let planted = t.root.join("politique-de-l-agent");
    std::fs::write(&planted, "reboot\n").unwrap();
    std::os::unix::fs::symlink(&planted, t.paths.trust.join(nodeop::POLICY_FILE)).unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_refused_without_run(&t, id, "lien symbolique");

    let t = Node::new();
    t.policy("reboot\n");
    std::fs::set_permissions(
        t.paths.trust.join(nodeop::POLICY_FILE),
        std::fs::Permissions::from_mode(0o666),
    )
    .unwrap();
    let id = t.submit(ServerOp::Reboot);
    t.pass();
    assert_refused_without_run(&t, id, "modifiable par d'autres");
}

// --- installation de test --------------------------------------------------------

struct Node {
    root: PathBuf,
    paths: NodePaths,
    runner: FakeRunner,
    /// Cle du plan de controle simule, et serveur vise (ecrits dans le
    /// dossier de confiance comme par `ciphera-agent join`).
    key: SigningKey,
    server: Uuid,
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

impl Node {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "ciphera-nodeop-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths = NodePaths::under(&root);
        std::fs::create_dir_all(paths.role.parent().unwrap()).unwrap();
        std::fs::write(&paths.role, "node\n").unwrap();
        std::fs::create_dir_all(paths.os_release.parent().unwrap()).unwrap();
        std::fs::write(&paths.os_release, "ID=debian\n").unwrap();
        std::fs::create_dir_all(paths.secrets.parent().unwrap()).unwrap();
        // Cree par install.sh --join (et par l'updater), root 0700.
        std::fs::create_dir_all(&paths.updater_state).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&paths.updater_state, std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let (key, _) = SigningKey::generate().unwrap();
        let server = Uuid::new_v4();
        nodeop::write_trust(&paths.trust, &key.public_key(), server).unwrap();
        Node {
            runner: FakeRunner::new(paths.results.clone()),
            root,
            paths,
            key,
            server,
        }
    }

    /// Ordre signe par le plan de controle simule, valable [`OP_TTL`].
    fn sign_as(&self, id: Uuid, op: &ServerOp) -> SignedOp {
        sign_with(&self.key, id, self.server, now() + OP_TTL.as_secs(), op)
    }

    /// Demande valide (JSON) pour un redemarrage signe d'identifiant `id`.
    fn request_json(&self, id: Uuid) -> Vec<u8> {
        serde_json::to_vec(&OpRequest {
            op_id: id,
            signed: self.sign_as(id, &ServerOp::Reboot),
        })
        .unwrap()
    }

    fn submit(&self, op: ServerOp) -> Uuid {
        let id = Uuid::new_v4();
        self.submit_signed(&self.sign_as(id, &op));
        id
    }

    fn submit_signed(&self, signed: &SignedOp) {
        nodeop::submit_in(&self.paths, signed).unwrap();
    }

    fn policy(&self, text: &str) {
        std::fs::write(self.paths.trust.join(nodeop::POLICY_FILE), text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                self.paths.trust.join(nodeop::POLICY_FILE),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
        }
    }

    /// Demande deposee telle quelle (contenu choisi par le test).
    fn drop_request(&self, id: Uuid, bytes: &[u8]) -> PathBuf {
        std::fs::create_dir_all(&self.paths.requests).unwrap();
        let path = self.paths.requests.join(format!("{id}.json"));
        std::fs::write(&path, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        path
    }

    fn pass(&self) -> nodeop::PassReport {
        Helper {
            paths: &self.paths,
            runner: &self.runner,
            ack_wait: Duration::from_secs(2),
        }
        .run_pass()
    }

    /// Resultat lu par l'agent (accuse depose).
    fn take(&self, id: Uuid) -> Option<ServerOpOutcome> {
        nodeop::take_result_in(&self.paths, id).unwrap()
    }

    fn result(&self, id: Uuid) -> Option<ServerOpOutcome> {
        self.take(id)
    }

    fn rejected(&self) -> usize {
        std::fs::read_dir(&self.paths.rejects)
            .map(|d| d.count())
            .unwrap_or(0)
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Ordre signe par `key` (action encodee comme le plan de controle).
fn sign_with(key: &SigningKey, id: Uuid, server: Uuid, not_after: u64, op: &ServerOp) -> SignedOp {
    let bytes = proto::encode_server_op(op).unwrap();
    shared::opsig::sign(key, id, server, not_after, bytes).unwrap()
}

fn tree_contains(dir: &Path, needle: &[u8]) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|e| {
        let p = e.path();
        let meta = std::fs::symlink_metadata(&p).unwrap();
        if meta.is_dir() {
            tree_contains(&p, needle)
        } else if meta.is_file() {
            let data = std::fs::read(&p).unwrap_or_default();
            data.windows(needle.len()).any(|w| w == needle)
        } else {
            false
        }
    })
}

/// Executeur simule : note chaque commande (jamais lancee), l'entree
/// standard, le delai, et si un resultat existait deja a cet instant.
struct FakeRunner {
    results: PathBuf,
    calls: Mutex<Vec<Vec<String>>>,
    stdin: Mutex<Vec<String>>,
    timeouts: Mutex<Vec<Duration>>,
    results_seen: Mutex<Vec<bool>>,
    fail: Mutex<Option<String>>,
    units: Mutex<Vec<Option<String>>>,
    /// Appele a chaque commande (etat observe, dossier remplace...).
    hook: Mutex<Option<RunHook>>,
}

type RunHook = Box<dyn Fn(&Cmd) + Send>;

impl FakeRunner {
    fn new(results: PathBuf) -> Self {
        FakeRunner {
            results,
            calls: Mutex::default(),
            stdin: Mutex::default(),
            timeouts: Mutex::default(),
            results_seen: Mutex::default(),
            fail: Mutex::default(),
            units: Mutex::default(),
            hook: Mutex::default(),
        }
    }

    fn on_run(&self, hook: impl Fn(&Cmd) + Send + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    fn units(&self) -> Vec<Option<String>> {
        self.units.lock().unwrap().clone()
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }

    /// Commande lancee dans l'unite transitoire (apres `--`), ou la commande
    /// elle-meme.
    fn inner(&self) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .map(|c| match c.iter().position(|a| a == "--") {
                Some(i) => c[i + 1..].to_vec(),
                None => c,
            })
            .collect()
    }

    fn stdin(&self) -> Vec<String> {
        self.stdin.lock().unwrap().clone()
    }

    fn timeouts(&self) -> Vec<Duration> {
        self.timeouts.lock().unwrap().clone()
    }

    fn results_seen(&self) -> Vec<bool> {
        self.results_seen.lock().unwrap().clone()
    }

    fn fail_with(&self, why: &str) {
        *self.fail.lock().unwrap() = Some(why.to_string());
    }
}

impl Runner for FakeRunner {
    fn run(&self, cmd: &Cmd) -> Result<(), String> {
        let mut argv = vec![cmd.program.to_string()];
        argv.extend(cmd.args.iter().cloned());
        self.calls.lock().unwrap().push(argv);
        self.timeouts.lock().unwrap().push(cmd.timeout);
        self.units.lock().unwrap().push(cmd.unit.clone());
        if let Some(hook) = self.hook.lock().unwrap().as_ref() {
            hook(cmd);
        }
        let seen = std::fs::read_dir(&self.results)
            .map(|d| {
                d.filter_map(Result::ok)
                    .any(|e| e.file_name().to_string_lossy().ends_with(".json"))
            })
            .unwrap_or(false);
        self.results_seen.lock().unwrap().push(seen);
        if let Some(input) = &cmd.stdin {
            self.stdin
                .lock()
                .unwrap()
                .push(String::from_utf8(input.to_vec()).unwrap());
        }
        match self.fail.lock().unwrap().clone() {
            Some(why) => Err(why),
            None => Ok(()),
        }
    }
}
