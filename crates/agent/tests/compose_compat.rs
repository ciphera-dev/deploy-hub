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
        message.starts_with("Fichier Compose refuse (2 points a corriger) : "),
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
    assert!(notices.contains("name 'shop' ignore"), "{notices}");
    assert!(
        notices.contains("reseaux declares neutralises"),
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
        json!([
            "CAP_CHOWN",
            "CAP_DAC_OVERRIDE",
            "CAP_FOWNER",
            "CAP_SETGID",
            "CAP_SETUID"
        ])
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

    // Alias invalides : refuses (espace .internal et prefixe ciphera- de
    // Ciphera, nom d'un service du fichier, majuscules...).
    for alias in [
        "db.internal",
        "Api",
        "-x",
        "a_b",
        "",
        "ciphera-proxy",
        "ciphera-x.y",
        "db",
        "api",
    ] {
        let text = format!(
            "services:\n  api:\n    image: nginx\n    networks:\n      front:\n        aliases: ['{alias}']\n  db:\n    image: postgres:17\n"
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
    // Au deploiement : nom normalise CAP_<NOM>, jamais la forme du fichier.
    let norm = json!({"name": PROJECT, "services": {"web": {"image": "nginx",
        "networks": {"default": null}, "cap_add": ["chown", "CAP_kill", " NET_BIND_SERVICE "]}}});
    let plan = ComposePlan::new(
        &norm,
        "web",
        ProjectId::new(),
        DeploymentId::new(),
        DeploymentId::new(),
    )
    .unwrap();
    assert_eq!(
        plan.file["services"]["web"]["cap_add"],
        json!(["CAP_CHOWN", "CAP_KILL", "CAP_NET_BIND_SERVICE"])
    );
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

// --- ulimits -----------------------------------------------------------------

#[test]
fn ulimits_bounded_and_scheduler_limits_refused() {
    let svc =
        |limits: &str| format!("services:\n  web:\n    image: nginx\n    ulimits: {limits}\n");
    for ok in [
        "{nofile: {soft: 20000, hard: 40000}}",
        "{nofile: 1048576}",
        "{nproc: 65536}",
        "{nproc: '512'}",
        "{memlock: 67108864}",
        "{memlock: {soft: 0, hard: 1024}}",
        "{core: 0}",
    ] {
        compose_policy::check(&repo(&svc(ok))).unwrap_or_else(|e| panic!("{ok} : {e}"));
    }
    for (bad, at) in [
        ("{rtprio: 99}", "services.web.ulimits.rtprio"),
        ("{rttime: -1}", "services.web.ulimits.rttime"),
        ("{nice: 40}", "services.web.ulimits.nice"),
        ("{nofile: 1048577}", "services.web.ulimits.nofile"),
        ("{nofile: -1}", "services.web.ulimits.nofile"),
        (
            "{nofile: {soft: 50000, hard: 40000}}",
            "services.web.ulimits.nofile",
        ),
        (
            "{nofile: {soft: 1, hard: 2, extra: 3}}",
            "services.web.ulimits.nofile",
        ),
        ("{nofile: {soft: 1}}", "services.web.ulimits.nofile"),
        ("{nproc: 65537}", "services.web.ulimits.nproc"),
        ("{memlock: 67108865}", "services.web.ulimits.memlock"),
        ("{memlock: -1}", "services.web.ulimits.memlock"),
        ("{core: 1}", "services.web.ulimits.core"),
        ("{stack: 8192}", "services.web.ulimits.stack"),
        ("{msgqueue: 1}", "services.web.ulimits.msgqueue"),
    ] {
        let err = compose_policy::check(&repo(&svc(bad))).expect_err(bad);
        assert_eq!(err.paths(), [at], "{bad}");
        assert!(
            ["retirez", "gardez", "jusqu'a", "seulement"]
                .iter()
                .any(|a| err.violations[0].reason.contains(a)),
            "{err}"
        );
    }
    // Forme normalisee : memes regles.
    let norm = |limits: Value| {
        json!({"name": PROJECT, "services": {"web": {"image": "nginx",
            "networks": {"default": null}, "ulimits": limits}}})
    };
    compose_policy::check(&normalized(&norm(
        json!({"nofile": {"soft": 1, "hard": 2}}),
    )))
    .unwrap();
    assert_eq!(
        compose_policy::check(&normalized(&norm(json!({"rtprio": 99}))))
            .unwrap_err()
            .paths(),
        ["services.web.ulimits.rtprio"]
    );
    // Au deploiement : ensemble modifie refuse, et le plan ne garde que les
    // limites acceptees.
    assert!(
        ComposePlan::new(
            &norm(json!({"rtprio": 99})),
            "web",
            ProjectId::new(),
            DeploymentId::new(),
            DeploymentId::new()
        )
        .is_err()
    );
    let plan = ComposePlan::new(
        &norm(json!({"nofile": {"soft": 1024, "hard": 2048}, "core": 0})),
        "web",
        ProjectId::new(),
        DeploymentId::new(),
        DeploymentId::new(),
    )
    .unwrap();
    assert_eq!(
        plan.file["services"]["web"]["ulimits"],
        json!({"core": 0, "nofile": {"soft": 1024, "hard": 2048}})
    );
}

// --- montages longs ------------------------------------------------------------

#[test]
fn long_mounts_sub_keys_and_types_are_whitelisted() {
    let svc =
        |vol: &str| format!("services:\n  web:\n    image: nginx\n    volumes:\n      - {vol}\n");
    for ok in [
        "{type: volume, source: data, target: /data, volume: {nocopy: true}}",
        "{type: volume, source: data, target: /data, read_only: true}",
        "{type: tmpfs, target: /tmp, tmpfs: {size: 1000000, mode: 1777}}",
        "{type: tmpfs, target: /run}",
        "data:/data",
        "/cache",
    ] {
        compose_policy::check(&repo(&svc(ok))).unwrap_or_else(|e| panic!("{ok} : {e}"));
    }
    for (bad, at) in [
        (
            "{type: volume, source: data, target: /data, volume: {subpath: ../..}}",
            "services.web.volumes[0].volume.subpath",
        ),
        (
            "{type: volume, source: data, target: /data, bind: {propagation: rshared}}",
            "services.web.volumes[0].bind",
        ),
        (
            "{type: volume, source: data, target: /data, consistency: cached}",
            "services.web.volumes[0].consistency",
        ),
        (
            "{type: tmpfs, target: /tmp, tmpfs: {size: 1m, uid: 0}}",
            "services.web.volumes[0].tmpfs.uid",
        ),
        (
            "{type: tmpfs, source: /etc, target: /tmp}",
            "services.web.volumes[0].source",
        ),
        (
            "{type: image, source: alpine, target: /img}",
            "services.web.volumes[0].type",
        ),
        (
            "{type: cluster, source: x, target: /x}",
            "services.web.volumes[0].type",
        ),
        (
            "{type: npipe, source: x, target: /x}",
            "services.web.volumes[0].type",
        ),
        // Lecteur Windows ou volume d'une seule lettre.
        ("'C:/data:/data'", "services.web.volumes[0]"),
        ("'c:/data:ro'", "services.web.volumes[0]"),
        ("'D:\\data:/data'", "services.web.volumes[0]"),
    ] {
        let err = compose_policy::check(&repo(&svc(bad))).expect_err(bad);
        assert_eq!(err.paths(), [at], "{bad}");
    }
    // Forme normalisee : memes sous-cles.
    let norm = json!({"name": PROJECT, "services": {"web": {"image": "nginx",
        "networks": {"default": null},
        "volumes": [{"type": "volume", "source": "data", "target": "/d", "volume": {"subpath": "x"}}]}},
        "volumes": {"data": {"name": format!("{PROJECT}_data")}}});
    assert_eq!(
        compose_policy::check(&normalized(&norm))
            .unwrap_err()
            .paths(),
        ["services.web.volumes[0].volume.subpath"]
    );
}

// --- textes recopies du fichier ---------------------------------------------------

#[test]
fn file_text_in_messages_is_cleaned_and_bounded() {
    // Cle avec retour a la ligne, separateur `;` et caractere bidi.
    let key = "evil\\nfake : ok ; services.x.privileged\\u202e";
    let long = "a".repeat(400);
    let text = format!(
        "services:\n  \"{key}\":\n    image: nginx\n    privileged: true\n  {long}:\n    image: nginx\n    pid: host\n"
    );
    let err = compose_policy::check(&repo(&text)).unwrap_err();
    // Deux cles refusees, plus le nom avec des points (D18).
    assert_eq!(err.violations.len(), 3);
    for v in &err.violations {
        assert!(!v.path.contains(['\n', '\r', ';', '\u{202e}']), "{v:?}");
        assert!(v.path.len() <= compose_policy::MAX_SHOWN_BYTES, "{v:?}");
        assert!(!v.reason.contains(';'), "{v:?}");
    }
    let message = err.to_string();
    assert!(!message.contains('\n'), "{message}");
    // Trois points exactement, separes deux fois.
    assert_eq!(
        message.matches(compose_policy::SEPARATOR).count(),
        2,
        "{message}"
    );

    // Premier point tres long : borne, la mention des autres survit.
    let many: String = (0..5)
        .map(|i| format!("  s{i}{long}:\n    image: nginx\n    privileged: true\n"))
        .collect();
    let err = compose_policy::check(&repo(&format!("services:\n{many}"))).unwrap_err();
    let message = err.to_string();
    assert!(
        message.len() <= proto::AgentState::MAX_OUTCOME_MESSAGE,
        "{message}"
    );
    assert!(message.contains("autre(s)"), "{message}");

    // Avertissements : noms nettoyes, bornes et en nombre limite.
    let nets: String = (0..50).map(|i| format!("  n{i}:\n")).collect();
    let text = format!(
        "name: \"x\\ny ; z\"\nservices:\n  web:\n    image: nginx\nnetworks:\n{nets}volumes:\n  data:\n    name: \"{long}\"\n"
    );
    let notices = compose_policy::notices(&repo(&text));
    for n in &notices {
        assert!(!n.contains(['\n', ';']), "{n}");
        assert!(n.len() < 1024, "{n}");
    }
    assert!(
        notices.iter().any(|n| n.contains("et 30 autre(s)")),
        "{notices:?}"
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
        message.starts_with("Fichier Compose refuse (6 points a corriger) : "),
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
        message.contains("autre(s), liste complete dans le journal du deploiement"),
        "{message}"
    );
}

// --- copies ------------------------------------------------------------------------

#[test]
fn repo_copies_are_bounded_in_depth() {
    let tmp = std::env::temp_dir().join(format!("ciphera-r61-depth-{}", DeploymentId::new()));
    let mut deep = tmp.join("src");
    for _ in 0..=repo_files::MAX_DEPTH + 1 {
        deep.push("d");
    }
    std::fs::create_dir_all(&deep).unwrap();
    let err = repo_files::copy(
        &tmp.join("src"),
        &tmp.join("copy"),
        &mut repo_files::Budget::default(),
    )
    .unwrap_err();
    assert!(err.contains("niveaux"), "{err}");
    // Juste a la borne : copie.
    let mut ok = tmp.join("ok");
    for _ in 0..repo_files::MAX_DEPTH {
        ok.push("d");
    }
    std::fs::create_dir_all(&ok).unwrap();
    repo_files::copy(
        &tmp.join("ok"),
        &tmp.join("ok-copy"),
        &mut repo_files::Budget::default(),
    )
    .unwrap();
    std::fs::remove_dir_all(&tmp).unwrap();
}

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

    // Entrees ignorees (liens) comptees aussi dans le budget.
    let links = tmp.path().join("links");
    std::fs::create_dir(&links).unwrap();
    for i in 0..repo_files::MAX_ENTRIES {
        std::os::unix::fs::symlink("/etc/passwd", links.join(format!("l{i}"))).unwrap();
    }
    let err = repo_files::copy(
        &links,
        &tmp.path().join("links-copy"),
        &mut repo_files::Budget::default(),
    )
    .unwrap_err();
    assert!(err.contains("fichiers"), "{err}");
}

/// Controle de derive avec l'apercu du plan de controle
/// (`compose_analysis`) : l'echantillon partage est refuse exactement aux
/// emplacements partages.
#[test]
fn shared_drift_sample_is_refused_where_the_preview_says() {
    let err = compose_policy::check(&repo(shared::compose_rules::DRIFT_SAMPLE)).unwrap_err();
    let mut expected: Vec<String> = shared::compose_rules::DRIFT_REFUSED
        .iter()
        .map(|p| format!("services.{p}"))
        .collect();
    expected.sort();
    assert_eq!(sorted(&err), expected, "{err:?}");
}

// --- build.args (C6) ---------------------------------------------------------------

#[test]
fn build_args_accepted_in_both_forms_reserved_and_oversized_refused() {
    let ok = "services:
  web:
    build:
      context: .
      dockerfile: Dockerfile
      args:
        NEXT_PUBLIC_SITE_URL: ${NEXT_PUBLIC_SITE_URL:-https://example.com}
        NEXT_PUBLIC_GOOGLE_SITE_VERIFICATION: ${NEXT_PUBLIC_GOOGLE_SITE_VERIFICATION:-}
  worker:
    build:
      context: .
      args: [\"A=1\", B, \"C=${C:?}\"]
";
    compose_policy::check(&repo(ok)).unwrap();
    // Forme normalisee (table, valeurs deja interpolees, `null` pour `B`).
    let mut doc = normalize(ok);
    doc["services"]["worker"]["build"]["args"] = json!({"A": "1", "B": null, "C": "x"});
    compose_policy::check(&normalized(&doc)).unwrap();

    let refused = "services:
  web:
    build:
      context: .
      args:
        BUILDKIT_SYNTAX: docker.io/autre/frontend
        HTTP_PROXY: http://example.com:3128
        no_proxy: example.com
        BUILDKIT_CACHE_MOUNT_NS: x
        TARGETPLATFORM: linux/arm64
        a-b: x
        LONG: LONGVALUE
        DOLLAR: a$1
  worker:
    build:
      context: .
      args: [\"A=1\", \"A=2\", 3]
";
    let long = "x".repeat(shared::compose_rules::MAX_BUILD_ARG_VALUE + 1);
    let err = compose_policy::check(&repo(&refused.replace("LONGVALUE", &long))).unwrap_err();
    assert_eq!(
        sorted(&err),
        [
            "services.web.build.args.BUILDKIT_CACHE_MOUNT_NS",
            "services.web.build.args.BUILDKIT_SYNTAX",
            "services.web.build.args.DOLLAR",
            "services.web.build.args.HTTP_PROXY",
            "services.web.build.args.LONG",
            "services.web.build.args.TARGETPLATFORM",
            "services.web.build.args.a-b",
            "services.web.build.args.no_proxy",
            "services.worker.build.args[1]",
            "services.worker.build.args[2]",
        ],
        "{err:?}"
    );

    // Trop d'arguments.
    let many: String = (0..=shared::compose_rules::MAX_BUILD_ARGS)
        .map(|i| format!("        A{i}: x\n"))
        .collect();
    let text = format!("services:\n  web:\n    build:\n      context: .\n      args:\n{many}");
    let err = compose_policy::check(&repo(&text)).unwrap_err();
    assert_eq!(sorted(&err), ["services.web.build.args"], "{err:?}");
}

// --- bases managees (D9, D18) ---------------------------------------------------

/// Un nom de service avec un point prendrait, sur le reseau d'une base,
/// l'alias `<nom>.db.internal` de cette base (Compose donne a chaque service
/// son nom comme alias) : refuse. Sans point, `api-internal` et `internal`
/// restent permis.
#[test]
fn compose_service_named_like_a_database_alias_is_refused() {
    for bad in ["web-db.db.internal", "a.b"] {
        let text = format!("services:\n  '{bad}':\n    image: nginx\n");
        let err = compose_policy::check(&repo(&text)).unwrap_err();
        assert_eq!(err.paths(), [format!("services.{bad}")], "{bad}");
        assert!(err.to_string().contains("point"), "{err}");
    }
    for ok in ["api-internal", "internal"] {
        let text = format!("services:\n  {ok}:\n    image: nginx\n");
        compose_policy::check(&repo(&text)).unwrap_or_else(|e| panic!("{ok} : {e}"));
    }
}

/// Le refus s'applique au build (fichier du depot et forme normalisee, par
/// `compose_policy::check`), au service construit comme au service d'image.
/// Un ensemble deja enregistre reste deployable sans base
/// (`check_bundle`) ; lie a une base, `ComposePlan::join_databases` le
/// refuse (test `deploy`).
#[test]
fn dotted_service_name_is_refused_at_build() {
    let text = "services:\n  web.app:\n    build: .\n  cache.v1:\n    image: redis:7\n";
    let err = compose_policy::check(&repo(text)).unwrap_err();
    assert_eq!(sorted(&err), ["services.cache.v1", "services.web.app"]);

    let norm = json!({
        "name": PROJECT,
        "services": {
            "web.app": {"build": {"context": root().to_string_lossy(), "dockerfile": "Dockerfile"},
                        "networks": {"default": null}},
            "cache.v1": {"image": "redis:7", "networks": {"default": null}}
        },
        "networks": {"default": {"name": format!("{PROJECT}_default")}}
    });
    let err = compose_policy::check(&normalized(&norm)).unwrap_err();
    assert!(err.paths().contains(&"services.web.app"), "{err}");
    assert!(err.paths().contains(&"services.cache.v1"), "{err}");

    let saved = json!({
        "name": PROJECT,
        "services": {"cache.v1": {"image": "redis:7", "networks": {"default": null}}}
    });
    compose_policy::check_bundle(&normalized(&saved), DeploymentId::new())
        .unwrap_or_else(|e| panic!("{e}"));
}

/// Un fichier qui declare ou rejoint lui-meme un reseau `ciphera-db-*` (par
/// sa cle ou son `name`), ou un alias qui imite celui d'une base, est
/// refuse : seul l'agent rattache l'environnement lie a sa base.
#[test]
fn compose_file_cannot_declare_a_database_network() {
    let db = "ciphera-db-0123456789abcdef0123456789abcdef";
    let by_name = format!(
        "services:\n  api:\n    image: nginx\n    networks: [data]\nnetworks:\n  data:\n    name: {db}\n    external: true\n"
    );
    let err = compose_policy::check(&repo(&by_name)).unwrap_err();
    assert_eq!(err.paths(), ["networks.data"]);
    assert!(err.to_string().contains("ciphera-db-"), "{err}");

    let by_key = format!(
        "services:\n  api:\n    image: nginx\n    networks:\n      {db}:\nnetworks:\n  {db}:\n    external: true\n"
    );
    let err = compose_policy::check(&repo(&by_key)).unwrap_err();
    assert_eq!(
        sorted(&err),
        [
            format!("networks.{db}"),
            format!("services.api.networks.{db}")
        ]
    );

    let listed = format!("services:\n  api:\n    image: nginx\n    networks: [{db}]\n");
    let err = compose_policy::check(&repo(&listed)).unwrap_err();
    assert_eq!(err.paths(), ["services.api.networks[0]"]);

    // Forme normalisee : le nom prefixe du projet reste reconnu.
    let norm = json!({
        "name": PROJECT,
        "services": {"api": {"image": "nginx", "networks": {"data": null}}},
        "networks": {"data": {"name": format!("{PROJECT}_{db}")}}
    });
    let err = compose_policy::check(&normalized(&norm)).unwrap_err();
    assert_eq!(err.paths(), ["networks.data"]);

    // Conteneur de la base vise par `network_mode` : refuse quelle que soit
    // la valeur.
    let text = format!("services:\n  api:\n    image: nginx\n    network_mode: container:{db}\n");
    let err = compose_policy::check(&repo(&text)).unwrap_err();
    assert_eq!(err.paths(), ["services.api.network_mode"]);

    // Nom interpole : accepte dans le fichier du depot (texte brut),
    // refuse dans la forme normalisee, ou la variable est resolue.
    let text = "services:\n  api:\n    image: nginx\n    networks: [data]\nnetworks:\n  data:\n    name: ${NET}\n    external: true\n";
    compose_policy::check(&repo(text)).unwrap_or_else(|e| panic!("{e}"));
    let norm = json!({
        "name": PROJECT,
        "services": {"api": {"image": "nginx", "networks": {"data": null}}},
        "networks": {"data": {"name": db, "external": true}}
    });
    let err = compose_policy::check(&normalized(&norm)).unwrap_err();
    assert_eq!(err.paths(), ["networks.data"]);

    // Alias qui imitent une base : deja hors des alias permis.
    for alias in ["shop.db.internal", db] {
        let text = format!(
            "services:\n  api:\n    image: nginx\n    networks:\n      default:\n        aliases: ['{alias}']\n"
        );
        let err = compose_policy::check(&repo(&text)).unwrap_err();
        assert_eq!(
            err.paths(),
            ["services.api.networks.default.aliases[0]"],
            "{alias}"
        );
    }
}
