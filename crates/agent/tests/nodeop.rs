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
    let id = Uuid::new_v4();
    let good = format!(r#"{{"op_id":"{id}","op":"Reboot"}}"#);
    assert_eq!(
        nodeop::parse_request(good.as_bytes()).unwrap(),
        OpRequest {
            op_id: id,
            op: ServerOp::Reboot
        }
    );
    let bad = format!(r#"{{"op_id":"{id}","op":"Reboot","command":"sh"}}"#);
    assert!(nodeop::parse_request(bad.as_bytes()).is_err());

    // Par le dossier des demandes : rejetee, refus rendu, rien lance.
    let t = Node::new();
    t.drop_request(id, bad.as_bytes());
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

    // Version valide : updater du noeud, dans une unite transitoire.
    let t = Node::new();
    let id = t.submit(ServerOp::AgentUpdate {
        version: "v0.2.0".into(),
    });
    t.pass();
    assert_eq!(t.result(id), Some(ServerOpOutcome::Done));
    assert_eq!(
        t.runner.inner(),
        vec![vec![
            "/usr/local/bin/ciphera-cli".to_string(),
            "updater".into(),
            "--version".into(),
            "v0.2.0".into()
        ]]
    );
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
    assert_eq!(t.take(id), Some(ServerOpOutcome::Done));
    // Pris une fois : accuse depose, plus rendu ensuite.
    assert!(nodeop::ready_results_in(&t.paths).is_empty());
    // Le passage suivant efface le resultat accuse.
    let report = t.pass();
    assert_eq!(report.handled, None);
    assert!(!t.paths.results.join(format!("{id}.json")).exists());
    assert_eq!(t.take(id), None);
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
    t.drop_request(
        id,
        format!(r#"{{"op_id":"{other}","op":"Reboot"}}"#).as_bytes(),
    );
    t.pass();
    assert!(t.runner.calls().is_empty());
    assert!(matches!(t.result(id), Some(ServerOpOutcome::Refused(_))));
    assert_eq!(t.result(other), None);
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
    let mut big = format!(r#"{{"op_id":"{id}","op":"Reboot"}}"#).into_bytes();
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
        Some(ServerOpOutcome::Refused(m)) => assert!(m.contains("serveur distant"), "{m}"),
        other => panic!("{other:?}"),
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
        other => panic!("{other:?}"),
    };
    assert_eq!(password.len(), nodeop::PASSWORD_LEN);
    assert!(
        password
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    // Applique par chpasswd sur l'entree standard, jamais en argument.
    let stdin = t.runner.stdin();
    assert_eq!(stdin, vec![format!("root:{}\n", password.as_str())]);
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
        Some(ServerOpOutcome::RootPassword(p)) => assert_ne!(p.as_str(), password.as_str()),
        other => panic!("{other:?}"),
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
        Some(ServerOpOutcome::Failed(m)) => assert!(m.contains("code 1"), "{m}"),
        other => panic!("{other:?}"),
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
    assert_eq!(t.result(id), Some(ServerOpOutcome::Done));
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
        other => panic!("{other:?}"),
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
    assert_eq!(t.result(id), Some(ServerOpOutcome::Done));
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
        Some(ServerOpOutcome::Refused(m)) => assert!(m.contains('2'), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(std::fs::read_to_string(&file).unwrap().contains(&key));

    // /root/.ssh absent : cree en 0700.
    let t = Node::new();
    let id = t.submit(ServerOp::SetSshKeys { keys: vec![key] });
    t.pass();
    assert_eq!(t.result(id), Some(ServerOpOutcome::Done));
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
    std::fs::write(&target, format!(r#"{{"op_id":"{id}","op":"Reboot"}}"#)).unwrap();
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
    t.drop_request(
        id,
        format!(r#"{{"op_id":"{id}","op":"Reboot"}}"#).as_bytes(),
    );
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
    let path = t.drop_request(
        id,
        format!(r#"{{"op_id":"{id}","op":"Reboot"}}"#).as_bytes(),
    );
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

// --- installation de test --------------------------------------------------------

struct Node {
    root: PathBuf,
    paths: NodePaths,
    runner: FakeRunner,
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
        Node {
            runner: FakeRunner::new(paths.results.clone()),
            root,
            paths,
        }
    }

    fn submit(&self, op: ServerOp) -> Uuid {
        let id = Uuid::new_v4();
        nodeop::submit_in(&self.paths, id, &op).unwrap();
        id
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
}

impl FakeRunner {
    fn new(results: PathBuf) -> Self {
        FakeRunner {
            results,
            calls: Mutex::default(),
            stdin: Mutex::default(),
            timeouts: Mutex::default(),
            results_seen: Mutex::default(),
            fail: Mutex::default(),
        }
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
