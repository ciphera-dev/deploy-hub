//! Compatibilite Compose sans recul de l'isolation (R61) : reseaux declares
//! neutralises, `name` des volumes ignore, `cap_add` limite au profil par
//! defaut de Docker, `logging` local borne, fichiers du depot montes en
//! lecture seule par copie, toutes les violations listees ensemble.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ciphera_agent::build::compose::{ComposeFile, bundle};
use ciphera_agent::build::compose_policy::{self, PolicyError};
use ciphera_agent::build::repo_files;
use ciphera_agent::deploy::compose::ComposePlan;
use ciphera_agent::docker::{AppLimits, project_network};
use proto::ImageRef;
use serde_json::{Map, Value, json};
use shared::ids::{DeploymentId, ProjectId};

/// Fichier Compose reel d'un utilisateur (noms et valeurs par defaut
/// neutralises), avec deux `cap_add: [DAC_READ_SEARCH]`.
const USER_FILE: &str = include_str!("fixtures/compose-r61/compose.yaml");
const DAC_READ_SEARCH: &str = "    cap_add: [DAC_READ_SEARCH]\n";
/// Projet Compose donne par Ciphera a la normalisation (`-p`).
const PROJECT: &str = "cp-test";

fn root() -> &'static Path {
    Path::new("/repo")
}

fn repo(text: &str) -> ComposeFile {
    ComposeFile::from_yaml(text, root(), root()).expect("YAML valide")
}

fn normalized(doc: &Value) -> ComposeFile {
    ComposeFile::from_normalized_json(doc.to_string().as_bytes(), root(), root()).unwrap()
}

fn sorted(e: &PolicyError) -> Vec<String> {
    let mut p: Vec<String> = e.paths().into_iter().map(String::from).collect();
    p.sort();
    p
}

fn user_file_without_dac() -> String {
    let text = USER_FILE.replace(DAC_READ_SEARCH, "");
    assert_eq!(USER_FILE.matches(DAC_READ_SEARCH).count(), 2);
    text
}

/// Forme normalisee approchee de `docker compose config --format json` :
/// projet `PROJECT`, reseaux d'un service en table, montages en forme
/// longue a chemin absolu, chemins de build et `env_file` absolus, volumes
/// nommes (`<projet>_<cle>` sans `name`).
fn normalize(text: &str) -> Value {
    let mut yaml: serde_norway::Value = serde_norway::from_str(text).unwrap();
    yaml.apply_merge().unwrap();
    let mut doc = serde_json::to_value(&yaml).unwrap();
    let obj = doc.as_object_mut().unwrap();
    obj.retain(|k, _| !k.starts_with("x-"));
    obj.insert("name".into(), json!(PROJECT));
    let abs = |p: &str| format!("/repo/{}", p.trim_start_matches("./"));
    for (_, svc) in obj["services"].as_object_mut().unwrap().iter_mut() {
        let svc = svc.as_object_mut().unwrap();
        let nets = match svc.remove("networks") {
            Some(Value::Array(names)) => names
                .into_iter()
                .map(|n| (n.as_str().unwrap().to_string(), Value::Null))
                .collect(),
            Some(Value::Object(m)) => m,
            _ => Map::from_iter([("default".to_string(), Value::Null)]),
        };
        svc.insert("networks".into(), Value::Object(nets));
        if let Some(Value::Array(vols)) = svc.get_mut("volumes") {
            for v in vols.iter_mut() {
                if let Some(short) = v.as_str().map(String::from) {
                    let parts: Vec<&str> = short.split(':').collect();
                    *v = if parts[0].starts_with('.') {
                        json!({"type": "bind", "source": abs(parts[0]), "target": parts[1],
                               "read_only": parts.get(2) == Some(&"ro"),
                               "bind": {"create_host_path": true}})
                    } else {
                        json!({"type": "volume", "source": parts[0], "target": parts[1], "volume": {}})
                    };
                }
            }
        }
        if let Some(Value::Object(b)) = svc.get_mut("build") {
            b.insert("context".into(), json!("/repo"));
        }
        if let Some(Value::Array(files)) = svc.get_mut("env_file") {
            for f in files.iter_mut() {
                if let Some(p) = f.get("path").and_then(Value::as_str).map(String::from) {
                    f["path"] = json!(abs(&p));
                }
            }
        }
    }
    if let Some(Value::Object(vols)) = obj.get_mut("volumes") {
        for (k, v) in vols.iter_mut() {
            if v.is_null() {
                *v = json!({});
            }
            v.as_object_mut()
                .unwrap()
                .entry("name")
                .or_insert_with(|| json!(format!("{PROJECT}_{k}")));
        }
    }
    doc
}

// --- fichier reel de l'utilisateur -----------------------------------------

#[test]
fn user_file_passes_without_dac_read_search_and_names_exactly_both_otherwise() {
    let expected = [
        "services.db-grants.cap_add[0]",
        "services.db-init.cap_add[0]",
    ];
    // Avec les deux DAC_READ_SEARCH : refuse, ces deux emplacements seuls.
    let err = compose_policy::check(&repo(USER_FILE)).unwrap_err();
    assert_eq!(sorted(&err), expected, "{err}");
    let message = err.to_string();
    assert!(
        message.starts_with("Fichier Compose refusé (2 points à corriger) : "),
        "{message}"
    );
    for at in expected {
        assert!(message.contains(at), "{message}");
    }
    assert!(message.contains("DAC_READ_SEARCH") && message.contains("retirez-la"));
    assert!(!message.contains("(("), "double parenthese : {message}");
    let err = compose_policy::check(&normalized(&normalize(USER_FILE))).unwrap_err();
    assert_eq!(sorted(&err), expected, "{err}");

    // Sans eux : accepte (depot et forme normalisee).
    let text = user_file_without_dac();
    compose_policy::check(&repo(&text)).unwrap_or_else(|e| panic!("{e}"));
    compose_policy::check(&normalized(&normalize(&text))).unwrap_or_else(|e| panic!("{e}"));

    // Avertissements : nom du projet, reseau et noms de volumes ignores.
    let notices = compose_policy::notices(&repo(&text)).join("\n");
    assert!(notices.contains("name « shop » ignoré"), "{notices}");
    assert!(
        notices.contains("réseaux déclarés neutralisés"),
        "{notices}"
    );
    assert!(notices.contains(": shop."), "{notices}");
    for key in ["postgres-data", "redis-data", "minio-data", "clamav-db"] {
        assert!(
            notices.contains(&format!("volumes.{key}.name")),
            "{notices}"
        );
    }
}

/// Images construites par le build `b` (`app`, `worker`, `migrate`).
fn built(b: DeploymentId) -> Vec<(String, ImageRef)> {
    ["app", "worker", "migrate"]
        .iter()
        .map(|s| {
            (
                s.to_string(),
                ImageRef(format!("ciphera.invalid/shop-production/{s}:{b}")),
            )
        })
        .collect()
}

fn mounts() -> BTreeMap<String, usize> {
    BTreeMap::from([("/repo/prisma/rls".to_string(), 0)])
}

/// Dossier temporaire sous `target/` (supprime a la fin).
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let d =
            std::path::absolute(format!("target/compose-compat/{}", DeploymentId::new())).unwrap();
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn user_bundle_is_neutralized_then_deployed_on_the_project_network_only() {
    let b = DeploymentId::new();
    let file = normalized(&normalize(&user_file_without_dac()));
    let out: Value = serde_json::from_str(&bundle(&file, &built(b), &mounts())).unwrap();
    // Aucun reseau declare dans l'ensemble ; chaque service sur `default`.
    assert!(out.get("networks").is_none(), "{out}");
    for (name, svc) in out["services"].as_object().unwrap() {
        assert_eq!(svc["networks"], json!({"default": null}), "{name}");
    }
    // Volumes du projet, jamais le nom demande.
    for key in ["postgres-data", "redis-data", "minio-data", "clamav-db"] {
        assert_eq!(out["volumes"][key]["name"], format!("{PROJECT}_{key}"));
    }
    // Montage du depot : repere de la copie, lecture seule.
    for svc in ["db-init", "db-grants"] {
        let v = &out["services"][svc]["volumes"][0];
        assert_eq!(v["source"], "ciphera-files/0", "{svc}");
        assert_eq!(v["read_only"], true);
        assert_eq!(v["bind"], json!({"create_host_path": false}));
    }
    let checked = normalized(&out);
    compose_policy::check_bundle(&checked, b).unwrap_or_else(|e| panic!("{e}"));

    // Plan de deploiement : copie presente sous `files_dir`.
    let files = Dir::new();
    let copy = repo_files::build_dir(&files.0, b).join("0");
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::write(copy.join("docker-init.sh"), "true\n").unwrap();
    let project = ProjectId::new();
    let plan = ComposePlan::with_files(
        &out,
        "app",
        project,
        DeploymentId::new(),
        b,
        AppLimits::node(),
        &files.0,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let f = &plan.file;
    assert_eq!(
        f["networks"],
        json!({"default": {"name": project_network(project), "external": true}})
    );
    let text = f.to_string();
    assert!(
        !text.contains("\"name\":\"shop\""),
        "reseau declare rejoint : {text}"
    );
    for (name, svc) in f["services"].as_object().unwrap() {
        assert_eq!(
            svc["networks"],
            json!({"default": {"aliases": [format!("{name}.internal")]}}),
            "{name}"
        );
        // Journaux du fichier (json-file 10m x 3), toujours bornes.
        assert_eq!(
            svc["logging"],
            json!({"driver": "json-file", "options": {"max-size": "10m", "max-file": "3"}}),
            "{name}"
        );
        let drop = svc["cap_drop"].as_array().unwrap();
        for cap in ciphera_agent::docker::APP_CAP_DROP {
            assert!(
                drop.iter().any(|c| c == "ALL" || c == cap),
                "{name} {drop:?}"
            );
        }
    }
    assert_eq!(
        f["services"]["postgres"]["cap_add"],
        json!(["CHOWN", "DAC_OVERRIDE", "FOWNER", "SETGID", "SETUID"])
    );
    let mount = &f["services"]["db-init"]["volumes"][0];
    assert_eq!(mount["source"], copy.to_str().unwrap());
    assert_eq!(mount["target"], "/rls");
    assert_eq!(mount["read_only"], true);
    assert_eq!(
        f["volumes"]["postgres-data"]["name"],
        format!("{PROJECT}_postgres-data")
    );

    // Copie absente (supprimee) : deploiement refuse.
    std::fs::remove_dir_all(&copy).unwrap();
    let err = ComposePlan::with_files(
        &out,
        "app",
        project,
        DeploymentId::new(),
        b,
        AppLimits::node(),
        &files.0,
    )
    .unwrap_err();
    assert!(err.contains("copie"), "{err}");
}

// --- reseaux -----------------------------------------------------------------

#[test]
fn declared_networks_are_neutralized_and_aliases_kept() {
    let text = "
services:
  api:
    image: nginx
    networks:
      front:
        aliases: [api-v1, api.local]
        ipv4_address: 10.9.0.5
      hijack:
  db:
    image: postgres:17
    networks: [hijack]
networks:
  front:
    driver: bridge
    internal: true
    ipam: {config: [{subnet: 10.9.0.0/24}]}
  hijack:
    name: ciphera-internal
    external: true
";
    compose_policy::check(&repo(text)).unwrap_or_else(|e| panic!("{e}"));
    let notices = compose_policy::notices(&repo(text)).join("\n");
    assert!(notices.contains("front, hijack"), "{notices}");
    assert!(
        notices.contains("services.api.networks.front.ipv4_address"),
        "{notices}"
    );

    let norm = json!({
        "name": PROJECT,
        "services": {
            "api": {"image": "nginx", "networks": {
                "front": {"aliases": ["api-v1", "api.local"], "ipv4_address": "10.9.0.5"},
                "hijack": null}},
            "db": {"image": "postgres:17", "networks": {"hijack": null}}
        },
        "networks": {
            "front": {"name": format!("{PROJECT}_front"), "driver": "bridge", "internal": true,
                      "ipam": {"config": [{"subnet": "10.9.0.0/24"}]}},
            "hijack": {"name": "ciphera-internal", "external": true}
        }
    });
    compose_policy::check(&normalized(&norm)).unwrap_or_else(|e| panic!("{e}"));
    let out: Value =
        serde_json::from_str(&bundle(&normalized(&norm), &[], &BTreeMap::new())).unwrap();
    assert!(out.get("networks").is_none());
    assert_eq!(
        out["services"]["api"]["networks"],
        json!({"default": {"aliases": ["api-v1", "api.local"]}})
    );
    assert_eq!(out["services"]["db"]["networks"], json!({"default": null}));
    let b = DeploymentId::new();
    compose_policy::check_bundle(&normalized(&out), b).unwrap();
    let project = ProjectId::new();
    let plan = ComposePlan::new(&out, "api", project, DeploymentId::new(), b).unwrap();
    assert_eq!(
        plan.file["services"]["api"]["networks"],
        json!({"default": {"aliases": ["api.internal", "api-v1", "api.local"]}})
    );
    let text = plan.file.to_string();
    assert!(
        !text.contains("ciphera-internal") && !text.contains("hijack") && !text.contains("front"),
        "{text}"
    );
    assert_eq!(
        plan.file["networks"],
        json!({"default": {"name": project_network(project), "external": true}})
    );

    // Ensemble enregistre avec un reseau declare (ancien ou modifie) : refuse.
    assert!(ComposePlan::new(&norm, "api", project, DeploymentId::new(), b).is_err());

    // Alias invalides : refuses (espace .internal de Ciphera, majuscules...).
    for alias in ["db.internal", "Api", "-x", "a_b", ""] {
        let text = format!(
            "services:\n  api:\n    image: nginx\n    networks:\n      front:\n        aliases: ['{alias}']\n"
        );
        let err = compose_policy::check(&repo(&text)).unwrap_err();
        assert_eq!(
            err.paths(),
            ["services.api.networks.front.aliases[0]"],
            "{alias}"
        );
    }
}

// --- volumes -------------------------------------------------------------------

#[test]
fn volume_name_is_ignored_and_the_project_name_is_forced() {
    let text = "services:\n  db:\n    image: postgres:17\n    volumes: [data:/var/lib/postgresql/data]\nvolumes:\n  data:\n    name: other-project_data\n";
    compose_policy::check(&repo(text)).unwrap();
    let norm = json!({
        "name": PROJECT,
        "services": {"db": {"image": "postgres:17", "networks": {"default": null},
            "volumes": [{"type": "volume", "source": "data", "target": "/var/lib/postgresql/data"}]}},
        "volumes": {"data": {"name": "other-project_data"}}
    });
    compose_policy::check(&normalized(&norm)).unwrap();
    let out: Value =
        serde_json::from_str(&bundle(&normalized(&norm), &[], &BTreeMap::new())).unwrap();
    assert_eq!(out["volumes"]["data"]["name"], format!("{PROJECT}_data"));
    let b = DeploymentId::new();
    let plan = ComposePlan::new(&out, "db", ProjectId::new(), DeploymentId::new(), b).unwrap();
    assert_eq!(
        plan.file["volumes"]["data"]["name"],
        format!("{PROJECT}_data")
    );
    // Ensemble modifie : nom d'un autre projet refuse au deploiement.
    let mut forged = out.clone();
    forged["volumes"]["data"]["name"] = json!("other-project_data");
    let err =
        ComposePlan::new(&forged, "db", ProjectId::new(), DeploymentId::new(), b).unwrap_err();
    assert!(err.contains("volumes.data.name"), "{err}");
    // external, driver, driver_opts : toujours refuses.
    for (extra, at) in [
        ("    external: true\n", "volumes.data.external"),
        ("    driver: local\n", "volumes.data.driver"),
        (
            "    driver_opts: {o: bind, device: /etc}\n",
            "volumes.data.driver_opts",
        ),
    ] {
        let text = format!("services: {{}}\nvolumes:\n  data:\n{extra}");
        assert_eq!(
            compose_policy::check(&repo(&text)).unwrap_err().paths(),
            [at]
        );
    }
}

// --- capacites ---------------------------------------------------------------

#[test]
fn cap_add_only_from_the_docker_default_profile() {
    for cap in compose_policy::ALLOWED_CAP_ADD {
        for spelled in [
            cap.to_string(),
            format!("CAP_{cap}"),
            cap.to_ascii_lowercase(),
        ] {
            let text = format!("services:\n  web:\n    image: nginx\n    cap_add: ['{spelled}']\n");
            compose_policy::check(&repo(&text)).unwrap_or_else(|e| panic!("{spelled} : {e}"));
        }
    }
    for cap in [
        "DAC_READ_SEARCH",
        "SYS_ADMIN",
        "NET_ADMIN",
        "NET_RAW",
        "MKNOD",
        "SYS_PTRACE",
        "ALL",
        "cap_sys_admin",
        "AUDIT_WRITE",
        "SETPCAP",
        "SYS_MODULE",
        "BPF",
        "SYS_RAWIO",
        "",
        "$X",
    ] {
        let text = format!("services:\n  web:\n    image: nginx\n    cap_add: [CHOWN, '{cap}']\n");
        let err = compose_policy::check(&repo(&text)).unwrap_err();
        assert_eq!(err.paths(), ["services.web.cap_add[1]"], "{cap}");
    }
    // Forme normalisee et ensemble : memes regles.
    let norm = json!({"name": PROJECT, "services": {"web": {"image": "nginx",
        "networks": {"default": null}, "cap_add": ["SYS_ADMIN"]}}});
    assert!(compose_policy::check(&normalized(&norm)).is_err());
    assert!(
        ComposePlan::new(
            &norm,
            "web",
            ProjectId::new(),
            DeploymentId::new(),
            DeploymentId::new()
        )
        .is_err()
    );
}

// --- journaux ----------------------------------------------------------------

#[test]
fn logging_only_local_drivers_with_bounded_rotation() {
    let svc =
        |logging: &str| format!("services:\n  web:\n    image: nginx\n    logging: {logging}\n");
    for ok in [
        "{driver: json-file, options: {max-size: 10m, max-file: '3'}}",
        "{driver: local, options: {max-size: 100m, max-file: 10, compress: 'true'}}",
        "{options: {max-size: 1k}}",
        "{driver: json-file}",
    ] {
        compose_policy::check(&repo(&svc(ok))).unwrap_or_else(|e| panic!("{ok} : {e}"));
    }
    for (bad, at) in [
        ("{driver: syslog}", "services.web.logging.driver"),
        ("{driver: gelf}", "services.web.logging.driver"),
        ("{driver: fluentd}", "services.web.logging.driver"),
        ("{driver: awslogs}", "services.web.logging.driver"),
        ("{driver: journald}", "services.web.logging.driver"),
        (
            "{options: {syslog-address: 'udp://1.2.3.4:514'}}",
            "services.web.logging.options.syslog-address",
        ),
        ("{options: {tag: x}}", "services.web.logging.options.tag"),
        (
            "{options: {max-size: 101m}}",
            "services.web.logging.options.max-size",
        ),
        (
            "{options: {max-size: 1g}}",
            "services.web.logging.options.max-size",
        ),
        (
            "{options: {max-file: '11'}}",
            "services.web.logging.options.max-file",
        ),
        (
            "{options: {max-file: 0}}",
            "services.web.logging.options.max-file",
        ),
        (
            "{options: {compress: yes-please}}",
            "services.web.logging.options.compress",
        ),
    ] {
        let err = compose_policy::check(&repo(&svc(bad))).unwrap_err();
        assert_eq!(err.paths(), [at], "{bad}");
    }
    // Au deploiement : pilote et rotation du fichier, en texte.
    let norm = json!({"name": PROJECT, "services": {"web": {"image": "nginx",
        "networks": {"default": null},
        "logging": {"driver": "local", "options": {"max-size": "20m", "max-file": 5, "compress": true}}}}});
    let plan = ComposePlan::new(
        &norm,
        "web",
        ProjectId::new(),
        DeploymentId::new(),
        DeploymentId::new(),
    )
    .unwrap();
    assert_eq!(
        plan.file["services"]["web"]["logging"],
        json!({"driver": "local", "options": {"max-size": "20m", "max-file": "5", "compress": "true"}})
    );
}

// --- montages du depot -----------------------------------------------------------

#[test]
fn repo_mounts_read_only_inside_the_repo_only() {
    let svc =
        |vol: &str| format!("services:\n  web:\n    image: nginx\n    volumes:\n      - {vol}\n");
    for ok in [
        "./prisma/rls:/rls:ro",
        "./config.toml:/etc/app.toml:readonly",
        ".:/src:ro",
        "{type: bind, source: ./conf, target: /conf, read_only: true}",
        "{type: bind, source: conf, target: /conf, read_only: true, bind: {create_host_path: false}}",
    ] {
        compose_policy::check(&repo(&svc(ok))).unwrap_or_else(|e| panic!("{ok} : {e}"));
    }
    for bad in [
        "./data:/data",
        "./data:/data:rw",
        "./data:/data:ro,z",
        "./data:/data:ro,rshared",
        "../data:/data:ro",
        "./a/../../data:/data:ro",
        "/etc:/etc-host:ro",
        "/var/run/docker.sock:/var/run/docker.sock:ro",
        "~/x:/x:ro",
        "'./$HOME:/x:ro'",
        "{type: bind, source: ./conf, target: /conf}",
        "{type: bind, source: ./conf, target: /conf, read_only: false}",
        "{type: bind, source: /etc, target: /conf, read_only: true}",
        "{type: bind, source: ../x, target: /conf, read_only: true}",
        "{type: bind, source: ./conf, target: /conf, read_only: true, bind: {propagation: rshared}}",
        "{type: npipe, source: x, target: /x}",
    ] {
        let err = compose_policy::check(&repo(&svc(bad))).expect_err(bad);
        assert!(
            err.paths()
                .iter()
                .all(|p| p.starts_with("services.web.volumes[0]")),
            "{bad} : {err}"
        );
    }
    // Forme normalisee : chemin absolu dans le depot seulement.
    let norm = |source: &str| {
        json!({"name": PROJECT, "services": {"web": {"image": "nginx",
        "networks": {"default": null},
        "volumes": [{"type": "bind", "source": source, "target": "/x", "read_only": true,
                     "bind": {"create_host_path": true}}]}}})
    };
    compose_policy::check(&normalized(&norm("/repo/prisma/rls"))).unwrap();
    for bad in [
        "/etc",
        "/repo/../etc",
        "/var/run/docker.sock",
        "prisma/rls",
        "ciphera-files/0",
    ] {
        assert!(
            compose_policy::check(&normalized(&norm(bad))).is_err(),
            "{bad}"
        );
    }
    // Ensemble : seulement le repere d'une copie du build.
    let b = DeploymentId::new();
    compose_policy::check_bundle(&normalized(&norm("ciphera-files/0")), b).unwrap();
    for bad in [
        "/repo/prisma/rls",
        "/etc",
        "ciphera-files/../../etc",
        "ciphera-files/01",
    ] {
        assert!(
            compose_policy::check_bundle(&normalized(&norm(bad)), b).is_err(),
            "{bad}"
        );
    }
}

// --- messages ------------------------------------------------------------------

#[test]
fn every_violation_is_listed_with_its_path_and_an_action() {
    let text = "
services:
  web:
    image: nginx
    privileged: true
    ports: ['80:80']
    cap_add: [SYS_ADMIN]
    volumes: ['/etc:/etc-host']
    logging: {driver: syslog}
volumes:
  data:
    external: true
";
    let err = compose_policy::check(&repo(text)).unwrap_err();
    assert_eq!(
        sorted(&err),
        [
            "services.web.cap_add[0]",
            "services.web.logging.driver",
            "services.web.ports",
            "services.web.privileged",
            "services.web.volumes[0]",
            "volumes.data.external",
        ]
    );
    for v in &err.violations {
        assert!(
            [
                "retirez",
                "utilisez",
                "remplacez",
                "ajoutez",
                "montez",
                "gardez"
            ]
            .iter()
            .any(|a| v.reason.contains(a)),
            "{v}"
        );
    }
    let message = err.to_string();
    assert!(
        message.starts_with("Fichier Compose refusé (6 points à corriger) : "),
        "{message}"
    );
    // Message borne : les premiers points, puis le nombre des autres.
    assert!(
        message.len() <= proto::AgentState::MAX_OUTCOME_MESSAGE,
        "{message}"
    );
    let shown = err
        .paths()
        .into_iter()
        .filter(|p| message.contains(p))
        .count();
    assert!(shown >= 2, "{message}");
    if shown < 6 {
        assert!(
            message.contains(&format!("et {} autre(s)", 6 - shown)),
            "{message}"
        );
    }

    // Beaucoup de violations : message borne, la suite renvoie au journal.
    let many: String = (0..40)
        .map(|i| format!("  s{i}:\n    image: nginx\n    privileged: true\n"))
        .collect();
    let err = compose_policy::check(&repo(&format!("services:\n{many}"))).unwrap_err();
    assert_eq!(err.violations.len(), 40);
    let message = err.to_string();
    assert!(
        message.len() <= proto::AgentState::MAX_OUTCOME_MESSAGE,
        "{}",
        message.len()
    );
    assert!(
        message.contains("autre(s), liste complète dans le journal du déploiement"),
        "{message}"
    );
}

// --- copies ------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn repo_copies_are_readable_never_follow_links_and_are_bounded() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("rls");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("docker-init.sh"), "#!/bin/sh\ntrue\n").unwrap();
    std::fs::set_permissions(
        src.join("docker-init.sh"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    std::fs::write(src.join("sub/policy.sql"), "select 1;\n").unwrap();
    std::os::unix::fs::symlink("/etc/passwd", src.join("passwd")).unwrap();
    std::os::unix::fs::symlink("sub", src.join("loop")).unwrap();
    let dst = tmp.path().join("copy");
    let copied = repo_files::copy(&src, &dst, &mut repo_files::Budget::default()).unwrap();
    assert_eq!(copied.files, 2);
    assert_eq!(copied.skipped, 2);
    assert!(std::fs::symlink_metadata(dst.join("passwd")).is_err());
    assert!(std::fs::symlink_metadata(dst.join("loop")).is_err());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dst), 0o755);
    assert_eq!(mode(&dst.join("sub")), 0o755);
    assert_eq!(mode(&dst.join("docker-init.sh")), 0o644);
    assert_eq!(
        std::fs::read_to_string(dst.join("sub/policy.sql")).unwrap(),
        "select 1;\n"
    );

    // Taille bornee (fichier creux de 64 Mio + 1).
    let big = tmp.path().join("big");
    std::fs::create_dir(&big).unwrap();
    std::fs::File::create(big.join("blob"))
        .unwrap()
        .set_len(repo_files::MAX_BYTES + 1)
        .unwrap();
    let err = repo_files::copy(
        &big,
        &tmp.path().join("big-copy"),
        &mut repo_files::Budget::default(),
    )
    .unwrap_err();
    assert!(err.contains("Mio"), "{err}");

    // Nombre de fichiers borne.
    let many = tmp.path().join("many");
    std::fs::create_dir(&many).unwrap();
    for i in 0..repo_files::MAX_ENTRIES {
        std::fs::write(many.join(format!("f{i}")), "").unwrap();
    }
    let err = repo_files::copy(
        &many,
        &tmp.path().join("many-copy"),
        &mut repo_files::Budget::default(),
    )
    .unwrap_err();
    assert!(err.contains("fichiers"), "{err}");
}
