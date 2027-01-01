//! Deploiements contre un vrai Docker (bollard, `docker compose`, healthcheck
//! HTTP reel sur le reseau du projet) : ignores par defaut, executes par le
//! job `agent-docker` de la CI (`cargo test -p ciphera-agent -- --ignored`).
//! Le proxy est remplace par un enregistreur des tables calculees.
#![cfg(unix)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bollard::Docker;
use bollard::query_parameters::{CreateImageOptions, RemoveContainerOptions};
use ciphera_agent::build::ProgressSink;
use ciphera_agent::build::local::LocalBackend;
use ciphera_agent::deploy::compose::{COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, CliCompose};
use ciphera_agent::deploy::probe::{HttpProbe, TcpProbe};
use ciphera_agent::deploy::{DeployConfig, Deployer};
use ciphera_agent::docker::{self, BollardDocker, DockerOps, Health};
use ciphera_agent::routes::RouteSink;
use ciphera_agent::state::StateDb;
use futures_util::StreamExt;
use proto::{
    AgentToControl, ComposeDeploy, DeploySpec, EnvValue, EnvVar, Healthcheck, ImageRef, Route,
    Stage, StageStatus, TlsMode,
};
use serde_json::json;
use shared::ids::{DeploymentId, EnvironmentId, ProjectId, ServiceId};
use tokio::sync::mpsc;

const APP_IMAGE: &str = "docker.io/library/nginx:alpine";
/// Sort aussitot (commande par defaut `sh` sans terminal) : jamais sain.
const BROKEN_IMAGE: &str = "docker.io/library/busybox:1.37";
const CACHE_IMAGE: &str = "docker.io/library/redis:7-alpine";

#[derive(Clone, Default)]
struct Routes(Arc<Mutex<Vec<Vec<Route>>>>);

impl RouteSink for Routes {
    fn apply(&self, routes: Vec<Route>) {
        self.0.lock().unwrap().push(routes);
    }
}

impl Routes {
    fn upstreams(&self, host: &str) -> Vec<SocketAddr> {
        self.0
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .iter()
            .find(|r| r.host == host)
            .unwrap()
            .upstreams
            .clone()
    }
}

type RealDeployer = Deployer<BollardDocker, TcpProbe, CliCompose<LocalBackend>, Routes>;

struct Bench {
    dir: PathBuf,
    db: StateDb,
    routes: Routes,
    deployer: Arc<RealDeployer>,
    docker: Arc<BollardDocker>,
    containers: Vec<String>,
    networks: Vec<String>,
    compose_projects: Vec<String>,
    /// Volumes a supprimer a la fin.
    volumes: Vec<String>,
}

impl Bench {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("ciphera-deploy-it-{}", DeploymentId::new()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = StateDb::open(&dir.join("state.db")).unwrap();
        let docker = Arc::new(BollardDocker::connect().unwrap());
        let routes = Routes::default();
        let cfg = DeployConfig {
            builds_dir: dir.join("builds").to_str().unwrap().into(),
            deploys_dir: dir.join("deploys").to_str().unwrap().into(),
            files_dir: dir.join("files").to_str().unwrap().into(),
            drain: Duration::from_secs(2),
            panel_upstream: None,
        };
        let backend = LocalBackend::connect(dir.join("absent.sock")).unwrap();
        let deployer = Arc::new(Deployer::new(
            docker.clone(),
            db.clone(),
            routes.clone(),
            TcpProbe::default(),
            CliCompose(Arc::new(backend)),
            cfg,
        ));
        Self {
            dir,
            db,
            routes,
            deployer,
            docker,
            containers: Vec::new(),
            networks: Vec::new(),
            compose_projects: Vec::new(),
            volumes: Vec::new(),
        }
    }

    async fn deploy(&self, spec: &DeploySpec) -> (Result<(), String>, Vec<(Stage, StageStatus)>) {
        let (tx, mut rx) = mpsc::channel(100_000);
        let sink = ProgressSink::new(spec.deployment_id, tx);
        let result = self
            .deployer
            .run(spec, &sink)
            .await
            .map_err(|e| e.to_string());
        drop(sink);
        let mut stages = Vec::new();
        while let Some(m) = rx.recv().await {
            if let AgentToControl::DeployProgress { stage, status, .. } = m {
                stages.push((stage, status));
            }
        }
        (result, stages)
    }

    /// Comme `deploy`, avec les lignes du journal du deploiement.
    async fn deploy_logged(
        &self,
        spec: &DeploySpec,
    ) -> (Result<(), String>, Vec<(Stage, StageStatus)>, Vec<String>) {
        let (tx, mut rx) = mpsc::channel(100_000);
        let sink = ProgressSink::new(spec.deployment_id, tx);
        let result = self
            .deployer
            .run(spec, &sink)
            .await
            .map_err(|e| e.to_string());
        drop(sink);
        let (mut stages, mut lines) = (Vec::new(), Vec::new());
        while let Some(m) = rx.recv().await {
            match m {
                AgentToControl::DeployProgress { stage, status, .. } => {
                    stages.push((stage, status))
                }
                AgentToControl::LogLine(l) => lines.push(l.line),
                _ => {}
            }
        }
        (result, stages, lines)
    }

    async fn cleanup(&self) {
        let api = Docker::connect_with_socket_defaults().unwrap();
        let mut names = self.containers.clone();
        for project in &self.compose_projects {
            if let Ok(list) = self
                .docker
                .list_managed(&[(COMPOSE_PROJECT_LABEL, project.as_str())])
                .await
            {
                names.extend(list.into_iter().map(|c| c.id.0));
            }
        }
        for name in names {
            let options = RemoveContainerOptions {
                force: true,
                ..Default::default()
            };
            let _ = api.remove_container(&name, Some(options)).await;
        }
        for network in &self.networks {
            let _ = api.remove_network(network).await;
        }
        for volume in &self.volumes {
            let _ = api
                .remove_volume(
                    volume,
                    None::<bollard::query_parameters::RemoveVolumeOptions>,
                )
                .await;
        }
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(self.cleanup()));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn pull(image: &str) {
    let api = Docker::connect_with_socket_defaults().unwrap();
    let options = CreateImageOptions {
        from_image: Some(image.to_string()),
        ..Default::default()
    };
    let mut steps = api.create_image(Some(options), None, None);
    while let Some(step) = steps.next().await {
        step.unwrap();
    }
}

fn route(host: &str, service: ServiceId) -> Route {
    Route {
        host: host.into(),
        path_prefix: "/".into(),
        upstreams: Vec::new(),
        redirect_to: None,
        tls: TlsMode::None,
        service: Some(service),
        panel_confirmed: false,
    }
}

fn app(project: ProjectId, service: ServiceId, image: &str, tries: u8) -> DeploySpec {
    DeploySpec {
        deployment_id: DeploymentId::new(),
        service_id: service,
        image: ImageRef(image.into()),
        internal_port: Some(80),
        project_id: project,
        healthcheck: Healthcheck {
            path: "/".into(),
            tries,
            interval_secs: 1,
        },
        compose: None,
        service_name: Some("web".into()),
        env: Vec::new(),
        environment_id: None,
        run_as: None,
        read_only_rootfs: false,
        database_networks: Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel : job agent-docker de la CI (cargo test -p ciphera-agent -- --ignored)"]
async fn real_docker_failed_v2_keeps_v1_then_healthy_v3_switches_and_stops_v1() {
    for image in [APP_IMAGE, BROKEN_IMAGE] {
        pull(image).await;
    }
    let mut bench = Bench::new();
    let (project, web) = (ProjectId::new(), ServiceId::new());
    bench.networks.push(docker::project_network(project));
    bench
        .deployer
        .apply_routes(vec![route("app.example.test", web)])
        .await
        .unwrap();

    // v1 : sain, servi.
    let v1 = app(project, web, APP_IMAGE, 30);
    bench
        .containers
        .push(format!("ciphera-d-{}", v1.deployment_id));
    let (result, stages) = bench.deploy(&v1).await;
    result.unwrap_or_else(|e| panic!("v1 : {e} ({stages:?})"));
    let v1_addr = bench.routes.upstreams("app.example.test")[0];
    TcpProbe::default().check(v1_addr, "/").await.unwrap();

    // v2 : ne demarre jamais -> echec, v1 sert toujours, v2 supprime.
    let v2 = app(project, web, BROKEN_IMAGE, 3);
    let v2_name = format!("ciphera-d-{}", v2.deployment_id);
    bench.containers.push(v2_name.clone());
    let (result, stages) = bench.deploy(&v2).await;
    assert!(result.is_err(), "{stages:?}");
    assert!(
        matches!(
            stages.last(),
            Some((Stage::Healthcheck, StageStatus::Failed { .. }))
        ),
        "{stages:?}"
    );
    assert_eq!(bench.routes.upstreams("app.example.test"), vec![v1_addr]);
    TcpProbe::default().check(v1_addr, "/").await.unwrap();
    let api = Docker::connect_with_socket_defaults().unwrap();
    assert!(
        api.inspect_container(&v2_name, None).await.is_err(),
        "v2 supprime"
    );

    // v3 : sain -> bascule, puis v1 arrete apres le drainage.
    let v3 = app(project, web, APP_IMAGE, 30);
    bench
        .containers
        .push(format!("ciphera-d-{}", v3.deployment_id));
    let (result, stages) = bench.deploy(&v3).await;
    result.unwrap_or_else(|e| panic!("v3 : {e} ({stages:?})"));
    let v3_addr = bench.routes.upstreams("app.example.test")[0];
    assert_ne!(v3_addr, v1_addr);
    TcpProbe::default().check(v3_addr, "/").await.unwrap();
    let v1_record = bench.db.record(v1.deployment_id).unwrap().unwrap();
    assert!(!v1_record.deployment.serving);
    assert_eq!(
        bench.docker.health(&v1_record.container).await.unwrap(),
        Health::Stopped
    );
    // Upstream : adresse sur le reseau du projet.
    let info = api
        .inspect_container(&format!("ciphera-d-{}", v3.deployment_id), None)
        .await
        .unwrap();
    let networks = info.network_settings.unwrap().networks.unwrap();
    assert_eq!(
        networks.keys().cloned().collect::<Vec<_>>(),
        vec![docker::project_network(project)]
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn real_compose_deploy_forces_every_service_onto_the_project_network() {
    for image in [APP_IMAGE, CACHE_IMAGE] {
        pull(image).await;
    }
    let mut bench = Bench::new();
    let (project, web) = (ProjectId::new(), ServiceId::new());
    let stable = format!("it{}-production", &DeploymentId::new().to_string()[..8]);
    bench.networks.push(docker::project_network(project));
    bench.compose_projects.push(stable.clone());
    bench
        .deployer
        .apply_routes(vec![route("shop.example.test", web)])
        .await
        .unwrap();
    let deployment = DeploymentId::new();
    bench
        .compose_projects
        .push(format!("ciphera-d-{deployment}"));
    let bundle = json!({
        "name": stable,
        "services": {
            "web": {
                "image": APP_IMAGE,
                "depends_on": {"cache": {"condition": "service_started", "required": true}},
                "networks": {"default": null},
                "environment": {"GREETING": "from-file"}
            },
            "cache": {"image": CACHE_IMAGE, "networks": {"default": null}}
        },
        "networks": {"default": {"name": format!("{stable}_default")}}
    });
    bench
        .db
        .put_bundle(deployment, &bundle.to_string())
        .unwrap();
    let spec = DeploySpec {
        deployment_id: deployment,
        service_id: web,
        image: ImageRef(APP_IMAGE.into()),
        internal_port: Some(80),
        project_id: project,
        healthcheck: Healthcheck {
            path: "/".into(),
            tries: 30,
            interval_secs: 1,
        },
        compose: Some(ComposeDeploy {
            service: "web".into(),
            bundle: deployment,
        }),
        service_name: Some("web".into()),
        // Ciphera l'emporte sur le fichier ; valeur avec `$` et espaces.
        env: vec![
            EnvVar {
                key: "GREETING".into(),
                value: EnvValue::new("from-ciphera".into()),
            },
            EnvVar {
                key: "API_TOKEN".into(),
                value: EnvValue::new("t0k$n with spaces".into()),
            },
        ],
        environment_id: None,
        run_as: None,
        read_only_rootfs: false,
        database_networks: Vec::new(),
    };
    let (result, stages) = bench.deploy(&spec).await;
    result.unwrap_or_else(|e| panic!("compose : {e} ({stages:?})"));
    let addr = bench.routes.upstreams("shop.example.test")[0];
    TcpProbe::default().check(addr, "/").await.unwrap();

    // Mesures (R65) : le conteneur servi dans `containers`, l'autre service
    // du projet Compose (`cache`) dans `components`, avec son nom Compose.
    let (tx, rx) = ciphera_agent::metrics::slot();
    ciphera_agent::metrics::sample_once(&*bench.docker, &bench.db, &tx).await;
    let sample = rx.borrow().clone().expect("mesure");
    assert!(
        sample
            .containers
            .iter()
            .any(|c| c.deployment_id == deployment && c.running),
        "{sample:?}"
    );
    let names: Vec<_> = sample
        .components
        .iter()
        .filter(|c| c.deployment_id == deployment)
        .map(|c| (c.name.as_str(), c.running, c.service_id))
        .collect();
    assert_eq!(names, vec![("cache", true, web)], "{sample:?}");

    // Chaque conteneur du projet : reseau du projet seul.
    let api = Docker::connect_with_socket_defaults().unwrap();
    let mut seen = Vec::new();
    for project_name in [stable.clone(), format!("ciphera-d-{deployment}")] {
        for c in bench
            .docker
            .list_managed(&[(COMPOSE_PROJECT_LABEL, project_name.as_str())])
            .await
            .unwrap()
        {
            let info = api.inspect_container(&c.id.0, None).await.unwrap();
            let env = info
                .config
                .as_ref()
                .and_then(|c| c.env.clone())
                .unwrap_or_default();
            for var in ["GREETING=from-ciphera", "API_TOKEN=t0k$n with spaces"] {
                assert!(env.iter().any(|e| e == var), "{}: {env:?}", c.name);
            }
            let networks = info.network_settings.unwrap().networks.unwrap();
            assert_eq!(
                networks.keys().cloned().collect::<Vec<_>>(),
                vec![docker::project_network(project)],
                "{}",
                c.name
            );
            let host = info.host_config.unwrap();
            assert!(
                host.security_opt
                    .clone()
                    .unwrap_or_default()
                    .iter()
                    .any(|o| o.starts_with("no-new-privileges")),
                "{}",
                c.name
            );
            // Memes limites que l'application simple, sans les avoir demandees.
            assert_eq!(host.pids_limit, Some(docker::APP_PIDS_LIMIT), "{}", c.name);
            let dropped = host.cap_drop.unwrap_or_default();
            for cap in ["NET_RAW", "MKNOD"] {
                assert!(
                    dropped.iter().any(|d| d.ends_with(cap)),
                    "{}: {dropped:?}",
                    c.name
                );
            }
            assert!(host.memory.unwrap_or(0) >= 256 << 20, "{}", c.name);
            assert!(host.nano_cpus.unwrap_or(0) >= 1_000_000_000, "{}", c.name);
            seen.push(c.name);
        }
    }
    assert_eq!(seen.len(), 2, "{seen:?}");

    // Retrait du deploiement servi : toute la pile Compose part.
    bench.deployer.remove(deployment).await;
    for project_name in [stable.clone(), format!("ciphera-d-{deployment}")] {
        assert!(
            bench
                .docker
                .list_managed(&[(COMPOSE_PROJECT_LABEL, project_name.as_str())])
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert!(bench.routes.upstreams("shop.example.test").is_empty());
}

/// R61 : ensemble issu d'un fichier avec reseau declare, volume `name` et
/// montage du depot en lecture seule (forme produite par
/// `build::compose::bundle`) : reseau du projet seul, alias gardes, volume
/// du projet, copie montee en lecture seule.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn real_compose_neutralized_networks_project_volumes_and_read_only_repo_files() {
    for image in [APP_IMAGE, CACHE_IMAGE] {
        pull(image).await;
    }
    let mut bench = Bench::new();
    let (project, web) = (ProjectId::new(), ServiceId::new());
    let stable = format!("it{}-production", &DeploymentId::new().to_string()[..8]);
    bench.networks.push(docker::project_network(project));
    bench.compose_projects.push(stable.clone());
    bench.volumes.push(format!("{stable}_data"));
    bench
        .deployer
        .apply_routes(vec![route("files.example.test", web)])
        .await
        .unwrap();
    let deployment = DeploymentId::new();
    bench
        .compose_projects
        .push(format!("ciphera-d-{deployment}"));
    // Copie faite par le build (ici a la main).
    let copy = bench
        .dir
        .join("files")
        .join(deployment.to_string())
        .join("0");
    std::fs::create_dir_all(&copy).unwrap();
    std::fs::write(
        copy.join("index.html"),
        "r61
",
    )
    .unwrap();
    let bundle = json!({
        "name": stable,
        "services": {
            "web": {
                "image": APP_IMAGE,
                "depends_on": {"cache": {"condition": "service_started", "required": true}},
                "networks": {"default": null},
                "volumes": [{"type": "bind", "source": "ciphera-files/0",
                             "target": "/usr/share/nginx/html/r61", "read_only": true,
                             "bind": {"create_host_path": false}}]
            },
            "cache": {
                "image": CACHE_IMAGE,
                "networks": {"default": {"aliases": ["kv"]}},
                "cap_drop": ["ALL"],
                "cap_add": ["SETGID", "SETUID"],
                "volumes": [{"type": "volume", "source": "data", "target": "/data"}]
            }
        },
        "volumes": {"data": {"name": format!("{stable}_data")}}
    });
    bench
        .db
        .put_bundle(deployment, &bundle.to_string())
        .unwrap();
    let spec = DeploySpec {
        deployment_id: deployment,
        service_id: web,
        image: ImageRef(APP_IMAGE.into()),
        internal_port: Some(80),
        project_id: project,
        healthcheck: Healthcheck {
            path: "/r61/index.html".into(),
            tries: 30,
            interval_secs: 1,
        },
        compose: Some(ComposeDeploy {
            service: "web".into(),
            bundle: deployment,
        }),
        service_name: Some("web".into()),
        env: Vec::new(),
        environment_id: None,
        run_as: None,
        read_only_rootfs: false,
        database_networks: Vec::new(),
    };
    let (result, stages) = bench.deploy(&spec).await;
    result.unwrap_or_else(|e| panic!("compose : {e} ({stages:?})"));

    let api = Docker::connect_with_socket_defaults().unwrap();
    let inspect = |project_name: String| {
        let api = api.clone();
        let docker = bench.docker.clone();
        async move {
            let c = docker
                .list_managed(&[(COMPOSE_PROJECT_LABEL, project_name.as_str())])
                .await
                .unwrap()
                .into_iter()
                .next()
                .expect("conteneur");
            api.inspect_container(&c.id.0, None).await.unwrap()
        }
    };
    let web_info = inspect(format!("ciphera-d-{deployment}")).await;
    let cache_info = inspect(stable.clone()).await;
    for info in [&web_info, &cache_info] {
        let networks = info.network_settings.clone().unwrap().networks.unwrap();
        assert_eq!(
            networks.keys().cloned().collect::<Vec<_>>(),
            vec![docker::project_network(project)]
        );
    }
    let cache_net = cache_info
        .network_settings
        .clone()
        .unwrap()
        .networks
        .unwrap();
    let aliases = cache_net[&docker::project_network(project)]
        .aliases
        .clone()
        .unwrap_or_default();
    assert!(aliases.iter().any(|a| a == "kv"), "{aliases:?}");
    assert!(aliases.iter().any(|a| a == "cache.internal"), "{aliases:?}");
    // Volume du projet.
    let mounts = cache_info.mounts.clone().unwrap_or_default();
    assert!(
        mounts
            .iter()
            .any(|m| m.name.as_deref() == Some(format!("{stable}_data").as_str())),
        "{mounts:?}"
    );
    // Copie du depot en lecture seule.
    let mounts = web_info.mounts.clone().unwrap_or_default();
    let repo = mounts
        .iter()
        .find(|m| m.destination.as_deref() == Some("/usr/share/nginx/html/r61"))
        .expect("montage du depot");
    assert_eq!(repo.rw, Some(false));
    assert_eq!(repo.source.as_deref(), copy.to_str());
    let caps = cache_info
        .host_config
        .clone()
        .unwrap()
        .cap_add
        .unwrap_or_default();
    assert!(
        caps.iter()
            .all(|c| c.ends_with("SETGID") || c.ends_with("SETUID")),
        "{caps:?}"
    );

    bench.deployer.remove(deployment).await;
    assert!(
        !bench
            .dir
            .join("files")
            .join(deployment.to_string())
            .exists()
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn real_compose_restart_leaves_previous_deployments_stopped() {
    for image in [APP_IMAGE, CACHE_IMAGE] {
        pull(image).await;
    }
    let mut bench = Bench::new();
    let (project, web) = (ProjectId::new(), ServiceId::new());
    let stable = format!("it{}-production", &DeploymentId::new().to_string()[..8]);
    bench.networks.push(docker::project_network(project));
    bench.compose_projects.push(stable.clone());
    bench
        .deployer
        .apply_routes(vec![route("shop.example.test", web)])
        .await
        .unwrap();
    let bundle = json!({
        "name": stable,
        "services": {
            "web": {
                "image": APP_IMAGE,
                "depends_on": {"cache": {"condition": "service_started", "required": true}},
                "networks": {"default": null}
            },
            "cache": {"image": CACHE_IMAGE, "networks": {"default": null}}
        },
        "networks": {"default": {"name": format!("{stable}_default")}}
    });
    let mut ids = Vec::new();
    for _ in 0..2 {
        let deployment = DeploymentId::new();
        bench
            .compose_projects
            .push(format!("ciphera-d-{deployment}"));
        bench
            .db
            .put_bundle(deployment, &bundle.to_string())
            .unwrap();
        let spec = DeploySpec {
            deployment_id: deployment,
            service_id: web,
            image: ImageRef(APP_IMAGE.into()),
            internal_port: Some(80),
            project_id: project,
            healthcheck: Healthcheck {
                path: "/".into(),
                tries: 30,
                interval_secs: 1,
            },
            compose: Some(ComposeDeploy {
                service: "web".into(),
                bundle: deployment,
            }),
            service_name: Some("web".into()),
            env: Vec::new(),
            environment_id: None,
            run_as: None,
            read_only_rootfs: false,
            database_networks: Vec::new(),
        };
        let (result, stages) = bench.deploy(&spec).await;
        result.unwrap_or_else(|e| panic!("compose : {e} ({stages:?})"));
        ids.push(deployment);
    }
    let (first, second) = (ids[0], ids[1]);
    let container = |id: DeploymentId| bench.db.record(id).unwrap().unwrap().container;
    assert_eq!(
        bench.docker.health(&container(first)).await.unwrap(),
        Health::Stopped,
        "l'ancien deploiement est arrete apres le drainage"
    );

    bench.deployer.restart(second).await;

    assert_eq!(
        bench.docker.health(&container(first)).await.unwrap(),
        Health::Stopped,
        "Redemarrer ne relance pas l'ancien deploiement"
    );
    assert_ne!(
        bench.docker.health(&container(second)).await.unwrap(),
        Health::Stopped
    );
}

fn cache_app(project: ProjectId, service: ServiceId) -> DeploySpec {
    DeploySpec {
        internal_port: None,
        compose: None,
        ..app(project, service, CACHE_IMAGE, 10)
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel : job agent-docker de la CI"]
async fn container_runs_as_requested_uid() {
    pull(CACHE_IMAGE).await;
    let mut bench = Bench::new();
    let (project, service) = (ProjectId::new(), ServiceId::new());
    bench.networks.push(docker::project_network(project));
    // Sans table de routes du plan de controle, `Switch` echoue.
    bench
        .deployer
        .apply_routes(vec![route("uid.example.test", service)])
        .await
        .unwrap();
    let spec = DeploySpec {
        run_as: Some("1000:1000".into()),
        read_only_rootfs: true,
        ..cache_app(project, service)
    };
    let name = format!("ciphera-d-{}", spec.deployment_id);
    bench.containers.push(name.clone());
    let (result, stages) = bench.deploy(&spec).await;
    result.unwrap_or_else(|e| panic!("deploiement : {e} ({stages:?})"));

    let api = Docker::connect_with_socket_defaults().unwrap();
    let info = api.inspect_container(&name, None).await.unwrap();
    assert_eq!(info.config.unwrap().user.as_deref(), Some("1000:1000"));
    let host = info.host_config.unwrap();
    assert_eq!(host.readonly_rootfs, Some(true));
    assert_eq!(
        host.tmpfs.unwrap().get("/tmp").map(String::as_str),
        Some("rw,nosuid,nodev,size=64m")
    );
    let dropped = host.cap_drop.unwrap();
    for cap in ["NET_RAW", "MKNOD", "AUDIT_WRITE", "SETPCAP"] {
        assert!(
            dropped.iter().any(|c| c.ends_with(cap)),
            "{cap} : {dropped:?}"
        );
    }
    // Le processus tourne bien sous l'uid demande : colonne `UID` numerique
    // (`-o pid,uid` : Docker exige la colonne PID ; jamais un nom resolu dans
    // les comptes de l'hote).
    let options = bollard::query_parameters::TopOptionsBuilder::default()
        .ps_args("-o pid,uid")
        .build();
    let top = api.top_processes(&name, Some(options)).await.unwrap();
    let uid_column = top
        .titles
        .unwrap()
        .iter()
        .position(|t| t.eq_ignore_ascii_case("UID"))
        .expect("colonne UID");
    let processes = top.processes.unwrap();
    assert!(!processes.is_empty());
    for process in processes {
        assert_eq!(process[uid_column].trim(), "1000", "{process:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel : job agent-docker de la CI"]
async fn root_reported_in_state() {
    pull(CACHE_IMAGE).await;
    let mut bench = Bench::new();
    let (project, service) = (ProjectId::new(), ServiceId::new());
    bench.networks.push(docker::project_network(project));
    // Sans table de routes du plan de controle, `Switch` echoue.
    bench
        .deployer
        .apply_routes(vec![route("root.example.test", service)])
        .await
        .unwrap();
    // Sans reglage : l'utilisateur de l'image (root pour redis), signale.
    let plain = cache_app(project, service);
    bench
        .containers
        .push(format!("ciphera-d-{}", plain.deployment_id));
    let (result, stages) = bench.deploy(&plain).await;
    result.unwrap_or_else(|e| panic!("deploiement : {e} ({stages:?})"));
    let record = bench.db.record(plain.deployment_id).unwrap().unwrap();
    assert!(record.deployment.runs_as_root);
    let state = ciphera_agent::reconcile::snapshot(bench.docker.as_ref(), &bench.db).await;
    let reported = state
        .iter()
        .find(|d| d.deployment_id == plain.deployment_id)
        .unwrap();
    assert!(reported.runs_as_root);

    // Avec un uid numerique non nul : plus root.
    let user = DeploySpec {
        run_as: Some("1000".into()),
        ..cache_app(project, service)
    };
    bench
        .containers
        .push(format!("ciphera-d-{}", user.deployment_id));
    let (result, stages) = bench.deploy(&user).await;
    result.unwrap_or_else(|e| panic!("deploiement : {e} ({stages:?})"));
    let state = ciphera_agent::reconcile::snapshot(bench.docker.as_ref(), &bench.db).await;
    let reported = state
        .iter()
        .find(|d| d.deployment_id == user.deployment_id)
        .unwrap();
    assert!(!reported.runs_as_root);
}

/// Ensemble Compose du projet Compose `stable` : service expose (nginx) et
/// cache (redis), chacun avec un volume nomme.
fn volume_bundle(stable: &str) -> serde_json::Value {
    json!({
        "name": stable,
        "services": {
            "web": {
                "image": APP_IMAGE,
                "depends_on": {"cache": {"condition": "service_started", "required": true}},
                "networks": {"default": null},
                "volumes": [{"type": "volume", "source": "data", "target": "/srv"}]
            },
            "cache": {
                "image": CACHE_IMAGE,
                "networks": {"default": null},
                "volumes": [{"type": "volume", "source": "cache", "target": "/data"}]
            }
        },
        "networks": {"default": {"name": format!("{stable}_default")}},
        "volumes": {
            "data": {"name": format!("{stable}_data")},
            "cache": {"name": format!("{stable}_cache")}
        }
    })
}

/// Deploie l'ensemble `volume_bundle` du projet `project` (environnement
/// `env`) ; renvoie le deploiement et le projet Compose stable.
async fn deploy_volume_bundle(
    bench: &mut Bench,
    project: ProjectId,
    env: EnvironmentId,
    web: ServiceId,
) -> (DeploymentId, String) {
    let stable = docker::compose_project_name(project, env);
    let deployment = DeploymentId::new();
    bench.networks.push(docker::project_network(project));
    bench.compose_projects.push(stable.clone());
    bench
        .compose_projects
        .push(format!("ciphera-d-{deployment}"));
    for key in ["data", "cache"] {
        bench.volumes.push(format!("{stable}_{key}"));
    }
    bench
        .db
        .put_bundle(deployment, &volume_bundle(&stable).to_string())
        .unwrap();
    let spec = DeploySpec {
        deployment_id: deployment,
        service_id: web,
        image: ImageRef(APP_IMAGE.into()),
        internal_port: Some(80),
        project_id: project,
        healthcheck: Healthcheck {
            path: "/".into(),
            tries: 30,
            interval_secs: 1,
        },
        compose: Some(ComposeDeploy {
            service: "web".into(),
            bundle: deployment,
        }),
        service_name: Some("web".into()),
        env: Vec::new(),
        environment_id: Some(env),
        run_as: None,
        read_only_rootfs: false,
        database_networks: Vec::new(),
    };
    let (result, stages) = bench.deploy(&spec).await;
    result.unwrap_or_else(|e| panic!("compose : {e} ({stages:?})"));
    (deployment, stable)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn remove_project_removes_services_network_and_volumes_when_purged() {
    for image in [APP_IMAGE, CACHE_IMAGE] {
        pull(image).await;
    }
    let mut bench = Bench::new();
    let (project, env, web) = (ProjectId::new(), EnvironmentId::new(), ServiceId::new());
    bench
        .deployer
        .apply_routes(vec![route("purge.example.test", web)])
        .await
        .unwrap();
    let (_, stable) = deploy_volume_bundle(&mut bench, project, env, web).await;
    let api = Docker::connect_with_socket_defaults().unwrap();
    for key in ["data", "cache"] {
        api.inspect_volume(&format!("{stable}_{key}"))
            .await
            .unwrap_or_else(|e| panic!("volume {key} : {e}"));
    }
    let label = project.to_string();
    assert_eq!(
        bench
            .docker
            .list_managed(&[(docker::PROJECT_LABEL, label.as_str())])
            .await
            .unwrap()
            .len(),
        2
    );

    bench.deployer.remove_project(project, true).await.unwrap();

    assert!(
        bench
            .docker
            .list_managed(&[(docker::PROJECT_LABEL, label.as_str())])
            .await
            .unwrap()
            .is_empty(),
        "services du projet supprimes"
    );
    assert!(
        api.inspect_network(&docker::project_network(project), None)
            .await
            .is_err(),
        "reseau du projet supprime"
    );
    for key in ["data", "cache"] {
        assert!(
            api.inspect_volume(&format!("{stable}_{key}"))
                .await
                .is_err(),
            "volume {key} supprime"
        );
    }
    assert!(bench.routes.upstreams("purge.example.test").is_empty());
    assert!(bench.db.deployments().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn new_project_same_name_gets_fresh_volumes() {
    for image in [APP_IMAGE, CACHE_IMAGE] {
        pull(image).await;
    }
    let mut bench = Bench::new();
    let (old_web, new_web) = (ServiceId::new(), ServiceId::new());
    bench
        .deployer
        .apply_routes(vec![
            route("old.example.test", old_web),
            route("new.example.test", new_web),
        ])
        .await
        .unwrap();
    // Projet « shop » supprime sans ses volumes : ils restent sur le noeud.
    let old = ProjectId::new();
    let (_, old_stable) =
        deploy_volume_bundle(&mut bench, old, EnvironmentId::new(), old_web).await;
    bench.deployer.remove_project(old, false).await.unwrap();
    let api = Docker::connect_with_socket_defaults().unwrap();
    api.inspect_volume(&format!("{old_stable}_data"))
        .await
        .expect("volume garde sans purge");

    // Nouveau projet « shop » (meme nom, autre UUID) : volumes neufs.
    let new = ProjectId::new();
    let (deployment, new_stable) =
        deploy_volume_bundle(&mut bench, new, EnvironmentId::new(), new_web).await;
    assert_ne!(old_stable, new_stable);
    let container = bench.db.record(deployment).unwrap().unwrap().container;
    let info = api.inspect_container(&container.0, None).await.unwrap();
    let volumes: Vec<String> = info
        .mounts
        .unwrap_or_default()
        .into_iter()
        .filter_map(|m| m.name)
        .collect();
    assert_eq!(volumes, vec![format!("{new_stable}_data")]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel : job agent-docker de la CI"]
async fn empty_project_networks_swept() {
    pull(APP_IMAGE).await;
    let mut bench = Bench::new();
    // Reseau d'un projet supprime pendant une absence de l'agent : vide.
    let gone = docker::project_network(ProjectId::new());
    bench.networks.push(gone.clone());
    bench.docker.ensure_network(&gone).await.unwrap();
    // Projet deploye : son reseau reste.
    let (live, web) = (ProjectId::new(), ServiceId::new());
    bench.networks.push(docker::project_network(live));
    bench
        .deployer
        .apply_routes(vec![route("live.example.test", web)])
        .await
        .unwrap();
    let spec = app(live, web, APP_IMAGE, 30);
    bench
        .containers
        .push(format!("ciphera-d-{}", spec.deployment_id));
    let (result, stages) = bench.deploy(&spec).await;
    result.unwrap_or_else(|e| panic!("deploiement : {e} ({stages:?})"));

    assert!(bench.deployer.sweep_networks().await >= 1);

    let api = Docker::connect_with_socket_defaults().unwrap();
    assert!(api.inspect_network(&gone, None).await.is_err());
    api.inspect_network(&docker::project_network(live), None)
        .await
        .expect("reseau du projet deploye garde");
}

/// Conteneur etiquete d'un deploiement absent de l'etat local (suppression
/// perdue) : garde tant qu'il tourne, supprime par le balayage une fois
/// arrete ; le deploiement enregistre reste.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel : job agent-docker de la CI"]
async fn orphan_labeled_container_swept() {
    pull(APP_IMAGE).await;
    let mut bench = Bench::new();
    let (project, web) = (ProjectId::new(), ServiceId::new());
    bench.networks.push(docker::project_network(project));
    bench
        .deployer
        .apply_routes(vec![route("orphan.example.test", web)])
        .await
        .unwrap();
    let kept = app(project, web, APP_IMAGE, 30);
    let orphan = app(project, web, APP_IMAGE, 30);
    for spec in [&kept, &orphan] {
        let name = format!("ciphera-d-{}", spec.deployment_id);
        bench.containers.push(name);
        let (result, stages) = bench.deploy(spec).await;
        result.unwrap_or_else(|e| panic!("deploiement : {e} ({stages:?})"));
    }
    // Etat local perdu pour le second (ancien agent, suppression en echec).
    let record = bench.db.record(orphan.deployment_id).unwrap().unwrap();
    assert!(bench.db.remove_deployment(orphan.deployment_id).unwrap());

    // En marche : garde (seul le plan de controle peut le retirer).
    bench.deployer.sweep_orphans_of_project(project).await;
    let api = Docker::connect_with_socket_defaults().unwrap();
    let orphan_name = format!("ciphera-d-{}", orphan.deployment_id);
    assert!(
        api.inspect_container(&orphan_name, None).await.is_ok(),
        "orphelin en marche garde"
    );

    // Arrete : supprime.
    bench.docker.stop(&record.container).await.unwrap();
    bench.deployer.sweep_orphans_of_project(project).await;

    assert!(
        api.inspect_container(&orphan_name, None).await.is_err(),
        "conteneur orphelin supprime"
    );
    assert!(
        api.inspect_container(&format!("ciphera-d-{}", kept.deployment_id), None)
            .await
            .is_ok(),
        "deploiement enregistre intact"
    );
}

/// Ensemble Compose du projet Compose `stable` : service expose `web`
/// (image `web_image`) qui depend de `cache` ; `worker` sans lien avec
/// `web` ; avec `extra`, un service de plus. `version` change la
/// configuration de `cache` et de `worker` (Compose les recree s'ils sont
/// relances).
fn worker_bundle(stable: &str, web_image: &str, version: &str, extra: bool) -> serde_json::Value {
    let mut bundle = json!({
        "name": stable,
        "services": {
            "web": {
                "image": web_image,
                "depends_on": {"cache": {"condition": "service_started", "required": true}},
                "networks": {"default": null}
            },
            "cache": {
                "image": CACHE_IMAGE,
                "networks": {"default": null},
                "environment": {"CACHE_VERSION": version}
            },
            "worker": {
                "image": CACHE_IMAGE,
                "networks": {"default": null},
                "environment": {"WORKER_VERSION": version}
            }
        },
        "networks": {"default": {"name": format!("{stable}_default")}}
    });
    if extra {
        bundle["services"]["extra"] = json!({
            "image": CACHE_IMAGE,
            "networks": {"default": null}
        });
    }
    bundle
}

/// Deploiement Compose de `bundle` (ensemble garde sous le nouveau
/// deploiement), `tries` essais du healthcheck.
fn compose_spec(
    bench: &mut Bench,
    project: ProjectId,
    web: ServiceId,
    bundle: &serde_json::Value,
    tries: u8,
) -> DeploySpec {
    // Au-dela, l'agent refuse l'ordre des `Start` (sans rien lancer).
    assert!(
        (1..=Healthcheck::MAX_TRIES).contains(&tries),
        "essais du healthcheck hors bornes : {tries}"
    );
    let deployment = DeploymentId::new();
    bench
        .compose_projects
        .push(format!("ciphera-d-{deployment}"));
    bench
        .db
        .put_bundle(deployment, &bundle.to_string())
        .unwrap();
    DeploySpec {
        deployment_id: deployment,
        service_id: web,
        image: ImageRef(APP_IMAGE.into()),
        internal_port: Some(80),
        project_id: project,
        healthcheck: Healthcheck {
            path: "/".into(),
            tries,
            interval_secs: 1,
        },
        compose: Some(ComposeDeploy {
            service: "web".into(),
            bundle: deployment,
        }),
        service_name: Some("web".into()),
        env: Vec::new(),
        environment_id: None,
        run_as: None,
        read_only_rootfs: false,
        database_networks: Vec::new(),
    }
}

/// Conteneur du service non expose `service` du projet Compose `stable`.
async fn service_container(bench: &Bench, stable: &str, service: &str) -> Option<String> {
    bench
        .docker
        .list_managed(&[
            (COMPOSE_PROJECT_LABEL, stable),
            (COMPOSE_SERVICE_LABEL, service),
        ])
        .await
        .unwrap()
        .into_iter()
        .next()
        .map(|c| c.id.0)
}

/// Projet Compose servi, puis un deploiement dont la sonde echoue (service
/// expose qui ne demarre jamais) : `worker`, sans lien avec le service
/// expose, n'est pas touche (meme conteneur, toujours en marche) bien que
/// sa configuration ait change ; `extra`, nouveau, est retire.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn failed_probe_leaves_unrelated_services_unchanged() {
    for image in [APP_IMAGE, BROKEN_IMAGE, CACHE_IMAGE] {
        pull(image).await;
    }
    let mut bench = Bench::new();
    let (project, web) = (ProjectId::new(), ServiceId::new());
    let stable = format!("it{}-production", &DeploymentId::new().to_string()[..8]);
    bench.networks.push(docker::project_network(project));
    bench.compose_projects.push(stable.clone());
    bench
        .deployer
        .apply_routes(vec![route("worker.example.test", web)])
        .await
        .unwrap();
    let v1 = compose_spec(
        &mut bench,
        project,
        web,
        &worker_bundle(&stable, APP_IMAGE, "1", false),
        30,
    );
    let (result, stages) = bench.deploy(&v1).await;
    result.unwrap_or_else(|e| panic!("v1 : {e} ({stages:?})"));
    let served = bench.routes.upstreams("worker.example.test");
    let worker = service_container(&bench, &stable, "worker")
        .await
        .expect("worker demarre");

    let v2 = compose_spec(
        &mut bench,
        project,
        web,
        &worker_bundle(&stable, BROKEN_IMAGE, "2", true),
        3,
    );
    let (result, stages) = bench.deploy(&v2).await;
    assert!(result.is_err(), "{stages:?}");
    assert!(
        matches!(
            stages.last(),
            Some((Stage::Healthcheck, StageStatus::Failed { .. }))
        ),
        "{stages:?}"
    );
    assert_eq!(
        service_container(&bench, &stable, "worker").await,
        Some(worker.clone()),
        "worker jamais relance avant la sonde"
    );
    assert_ne!(
        bench
            .docker
            .health(&docker::ContainerId(worker))
            .await
            .unwrap(),
        Health::Stopped
    );
    assert_eq!(
        service_container(&bench, &stable, "extra").await,
        None,
        "service nouveau retire"
    );
    assert_eq!(bench.routes.upstreams("worker.example.test"), served);
}

/// Configuration d'un conteneur relue par `inspect` : image, env,
/// etiquettes, en marche.
struct Inspected {
    image: String,
    env: Vec<String>,
    labels: std::collections::HashMap<String, String>,
    running: bool,
    /// Alias par reseau (sans l'identifiant court du conteneur), tries.
    aliases: Vec<(String, Vec<String>)>,
}

async fn inspected(id: &str) -> Inspected {
    let api = Docker::connect_with_socket_defaults().unwrap();
    let info = api
        .inspect_container(
            id,
            None::<bollard::query_parameters::InspectContainerOptions>,
        )
        .await
        .unwrap();
    let config = info.config.unwrap_or_default();
    let short = id.get(..12).unwrap_or(id).to_string();
    let mut aliases: Vec<(String, Vec<String>)> = info
        .network_settings
        .and_then(|n| n.networks)
        .unwrap_or_default()
        .into_iter()
        .map(|(net, e)| {
            let mut list: Vec<String> = e
                .aliases
                .unwrap_or_default()
                .into_iter()
                .filter(|a| *a != short)
                .collect();
            list.sort();
            (net, list)
        })
        .collect();
    aliases.sort();
    Inspected {
        aliases,
        image: info.image.unwrap_or_default(),
        env: config.env.unwrap_or_default(),
        labels: config.labels.unwrap_or_default(),
        running: info.state.and_then(|s| s.running).unwrap_or(false),
    }
}

/// Conteneurs du service non expose `service` du projet Compose `stable`.
async fn service_containers(bench: &Bench, stable: &str, service: &str) -> Vec<String> {
    bench
        .docker
        .list_managed(&[
            (COMPOSE_PROJECT_LABEL, stable),
            (COMPOSE_SERVICE_LABEL, service),
        ])
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.id.0)
        .collect()
}

/// Projet Compose servi (v1, `CACHE_VERSION=1`) ; renvoie le projet, le
/// service expose, le projet Compose stable et le conteneur de `cache`.
async fn served_cache_stack(
    bench: &mut Bench,
    host: &str,
) -> (ProjectId, ServiceId, String, String) {
    for image in [APP_IMAGE, BROKEN_IMAGE, CACHE_IMAGE] {
        pull(image).await;
    }
    let (project, web) = (ProjectId::new(), ServiceId::new());
    let stable = format!("it{}-production", &DeploymentId::new().to_string()[..8]);
    bench.networks.push(docker::project_network(project));
    bench.compose_projects.push(stable.clone());
    bench
        .deployer
        .apply_routes(vec![route(host, web)])
        .await
        .unwrap();
    let v1 = compose_spec(
        bench,
        project,
        web,
        &worker_bundle(&stable, APP_IMAGE, "1", false),
        30,
    );
    let (result, stages) = bench.deploy(&v1).await;
    result.unwrap_or_else(|e| panic!("v1 : {e} ({stages:?})"));
    let cache = service_container(bench, &stable, "cache")
        .await
        .expect("cache demarre");
    (project, web, stable, cache)
}

/// `cache` a de nouveau un seul conteneur, recree (pas celui d'avant ni
/// celui du deploiement en echec), avec la meme image, le meme env et les
/// memes etiquettes, en marche ; renvoie son identifiant.
async fn assert_cache_restored(
    bench: &Bench,
    stable: &str,
    old: &str,
    before: &Inspected,
) -> String {
    let now = service_containers(bench, stable, "cache").await;
    assert_eq!(now.len(), 1, "{now:?}");
    let now = now.into_iter().next().unwrap();
    assert_ne!(now, old, "dependance relancee puis recreee");
    let after = inspected(&now).await;
    assert_eq!(after.image, before.image);
    assert_eq!(after.env, before.env);
    assert!(
        after.env.iter().any(|v| v == "CACHE_VERSION=1"),
        "{:?}",
        after.env
    );
    assert_eq!(after.labels, before.labels);
    assert_eq!(after.aliases, before.aliases, "reseaux et alias");
    assert!(
        after
            .aliases
            .iter()
            .any(|(_, a)| a.iter().any(|x| x == "cache.internal")),
        "{:?}",
        after.aliases
    );
    assert!(after.running, "conteneur restaure demarre");
    now
}

/// Sonde en echec apres la mise a jour d'une dependance du service expose
/// (`cache`, variable changee) : `cache` est recree tel qu'il etait servi
/// (meme image, meme env vus par `inspect`) et demarre ; le journal le dit.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn failed_probe_restores_dependency_services() {
    let mut bench = Bench::new();
    let (project, web, stable, cache) = served_cache_stack(&mut bench, "dep.example.test").await;
    let before = inspected(&cache).await;

    let v2 = compose_spec(
        &mut bench,
        project,
        web,
        &worker_bundle(&stable, BROKEN_IMAGE, "2", false),
        3,
    );
    let (result, stages, lines) = bench.deploy_logged(&v2).await;
    assert!(result.is_err(), "{stages:?}");
    assert_cache_restored(&bench, &stable, &cache, &before).await;
    assert!(
        lines
            .iter()
            .any(|l| l.contains("services dépendants restaurés")
                && l.contains("cache")
                && !l.contains("worker")),
        "{lines:?}"
    );
}

/// Messages deja recus de `rx` : etapes et lignes du journal.
fn collect_messages(
    rx: &mut mpsc::Receiver<AgentToControl>,
    stages: &mut Vec<(Stage, StageStatus)>,
    lines: &mut Vec<String>,
) {
    while let Ok(m) = rx.try_recv() {
        match m {
            AgentToControl::DeployProgress { stage, status, .. } => stages.push((stage, status)),
            AgentToControl::LogLine(l) => lines.push(l.line),
            _ => {}
        }
    }
}

/// Annulation pendant la sonde, dependance deja mise a jour : meme
/// restauration.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn cancel_restores_dependency_services() {
    let mut bench = Bench::new();
    let (project, web, stable, cache) = served_cache_stack(&mut bench, "cancel.example.test").await;
    let before = inspected(&cache).await;

    // Le plus d'essais admis (au-dela, l'ordre est refuse des `Start`) :
    // la sonde dure assez pour l'annuler pendant qu'elle tourne.
    let v2 = compose_spec(
        &mut bench,
        project,
        web,
        &worker_bundle(&stable, BROKEN_IMAGE, "2", false),
        Healthcheck::MAX_TRIES,
    );
    let (tx, mut rx) = mpsc::channel(100_000);
    let (mut stages, mut lines) = (Vec::new(), Vec::new());
    bench.deployer.spawn_deploy(v2.clone(), tx.clone());
    // Sonde de v2 commencee : `cache` a deja ete mis a jour et le service
    // expose cree. Un deploiement conclu avant cela fait echouer le test
    // tout de suite, avec ses etapes.
    let mut probing = false;
    for _ in 0..240 {
        collect_messages(&mut rx, &mut stages, &mut lines);
        if stages.iter().any(|(st, s)| s.is_terminal(*st)) {
            panic!("v2 conclu avant l'annulation : {stages:?} {lines:?}");
        }
        if stages.contains(&(Stage::Healthcheck, StageStatus::Started)) {
            probing = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(probing, "sonde de v2 jamais commencee : {stages:?}");
    let exposed = format!("ciphera-d-{}", v2.deployment_id);
    assert!(
        !bench
            .docker
            .list_managed(&[(COMPOSE_PROJECT_LABEL, exposed.as_str())])
            .await
            .unwrap()
            .is_empty(),
        "service expose de v2 cree"
    );
    assert_ne!(
        service_container(&bench, &stable, "cache").await,
        Some(cache.clone()),
        "dependance mise a jour avant la sonde"
    );

    bench.deployer.stop(v2.deployment_id, &tx).await;

    assert_cache_restored(&bench, &stable, &cache, &before).await;
    drop(tx);
    collect_messages(&mut rx, &mut stages, &mut lines);
    assert!(
        matches!(stages.last(), Some((_, StageStatus::Cancelled))),
        "{stages:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("services dépendants restaurés") && l.contains("cache")),
        "{lines:?}"
    );
}

/// Conteneur restaure : memes etiquettes de Compose, `docker compose ps`
/// le reconnait comme le service `cache` du projet stable.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn restored_container_keeps_compose_labels() {
    let mut bench = Bench::new();
    let (project, web, stable, cache) = served_cache_stack(&mut bench, "labels.example.test").await;
    let before = inspected(&cache).await;

    let v2 = compose_spec(
        &mut bench,
        project,
        web,
        &worker_bundle(&stable, BROKEN_IMAGE, "2", false),
        3,
    );
    let (result, stages) = bench.deploy(&v2).await;
    assert!(result.is_err(), "{stages:?}");
    let restored = assert_cache_restored(&bench, &stable, &cache, &before).await;

    let out = std::process::Command::new("docker")
        .current_dir(&bench.dir)
        .args([
            "compose",
            "-p",
            stable.as_str(),
            "ps",
            "-a",
            "--no-trunc",
            "--format",
            "{{.Service}} {{.ID}}",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.lines().any(|l| {
            let mut parts = l.split_whitespace();
            parts.next() == Some("cache")
                && parts
                    .next()
                    .is_some_and(|id| restored.starts_with(id) || id.starts_with(&restored))
        }),
        "{text}"
    );
}

// --- bases managees : environnement lie (D9) ------------------------------------

/// Base PostgreSQL 17 du catalogue liee a l'environnement `env` de `project`,
/// avec ses propres mots de passe assembles a l'execution (aucun litteral).
fn linked_database(project: ProjectId, env: EnvironmentId) -> proto::DatabaseSpec {
    use shared::databases::{Engine, image_for};
    let pass = |p: &str| EnvValue::new([p, "Lien", "Base"].concat().repeat(3));
    proto::DatabaseSpec {
        database_id: shared::ids::DatabaseId::new(),
        engine: Engine::Postgresql,
        image: ImageRef(image_for(Engine::Postgresql, "17").unwrap().into()),
        name: format!("it{}", &DeploymentId::new().to_string()[..8]),
        link: Some(proto::DatabaseLink {
            project_id: project,
            environment_id: env,
        }),
        replicas: Vec::new(),
        app_password: pass("Appli"),
        admin_password: pass("Admin"),
        replication_password: Some(pass("Repli")),
    }
}

type RealDatabases = ciphera_agent::database::Databases<BollardDocker>;

/// Bases de l'agent sur le meme Docker, le meme etat local et le meme
/// registre des operations que le `Deployer` (comme `main`).
fn databases(bench: &Bench) -> RealDatabases {
    ciphera_agent::database::Databases::new(
        bench.docker.clone(),
        bench.db.clone(),
        bench.deployer.ops().clone(),
    )
}

async fn ensure_database(dbs: &RealDatabases, spec: &proto::DatabaseSpec) -> proto::DatabaseState {
    let (tx, mut rx) = mpsc::channel(16);
    dbs.ensure(spec.clone(), &tx).await;
    drop(tx);
    let mut last = None;
    while let Some(m) = rx.recv().await {
        if let AgentToControl::DatabaseStatus(s) = m {
            last = Some(s.state);
        }
    }
    last.expect("rapport de la base")
}

async fn remove_database(dbs: &RealDatabases, spec: &proto::DatabaseSpec) {
    let (tx, mut rx) = mpsc::channel(4);
    dbs.remove(spec.database_id, &tx).await;
    drop(tx);
    assert!(matches!(
        rx.recv().await,
        Some(AgentToControl::DatabaseRemoved { .. })
    ));
}

/// Reseaux du conteneur `name`.
async fn networks_of(name: &str) -> Vec<String> {
    let api = Docker::connect_with_socket_defaults().unwrap();
    let info = api.inspect_container(name, None).await.unwrap();
    let mut nets: Vec<String> = info
        .network_settings
        .and_then(|n| n.networks)
        .unwrap_or_default()
        .into_keys()
        .collect();
    nets.sort();
    nets
}

/// Depuis le conteneur `name` : le nom `host` se resout-il, et le port
/// 5432 de la base repond-il (busybox de l'image nginx:alpine) ?
fn reaches(name: &str, host: &str) -> (bool, bool) {
    let run = |args: &[&str]| {
        std::process::Command::new("docker")
            .args(args)
            .output()
            .unwrap()
            .status
            .success()
    };
    let resolves = run(&["exec", name, "getent", "hosts", host]);
    let connects = run(&["exec", name, "nc", "-z", "-w", "3", host, "5432"]);
    (resolves, connects)
}

/// Application simple et services Compose de l'environnement lie : sur le
/// reseau de la base, a cote de celui du projet, et la base leur repond.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel et docker compose : job agent-docker de la CI"]
async fn linked_env_containers_join_the_database_network() {
    for image in [APP_IMAGE, CACHE_IMAGE] {
        pull(image).await;
    }
    let mut bench = Bench::new();
    let (project, web, env) = (ProjectId::new(), ServiceId::new(), EnvironmentId::new());
    bench.networks.push(docker::project_network(project));
    bench
        .deployer
        .apply_routes(vec![route("app.example.test", web)])
        .await
        .unwrap();
    let dbs = databases(&bench);
    let db = linked_database(project, env);
    let network = docker::database_network(db.database_id);
    let host = shared::databases::host(&db.name);
    assert_eq!(
        ensure_database(&dbs, &db).await,
        proto::DatabaseState::Running
    );

    let mut simple = app(project, web, APP_IMAGE, 30);
    simple.environment_id = Some(env);
    simple.database_networks = vec![db.database_id];
    let name = format!("ciphera-d-{}", simple.deployment_id);
    bench.containers.push(name.clone());
    let (result, stages) = bench.deploy(&simple).await;
    result.unwrap_or_else(|e| panic!("application : {e} ({stages:?})"));
    let mut want = vec![docker::project_network(project), network.clone()];
    want.sort();
    assert_eq!(networks_of(&name).await, want);
    assert_eq!(reaches(&name, &host), (true, true));
    // L'application sort toujours par le reseau du projet (la base, interne,
    // ne donne aucune passerelle) : le healthcheck et les routes l'y joignent.
    let addr = bench.routes.upstreams("app.example.test")[0];
    TcpProbe::default().check(addr, "/").await.unwrap();

    // Compose : chaque service de l'environnement, expose compris.
    let stable = docker::compose_project_name(project, env);
    bench.compose_projects.push(stable.clone());
    let bundle = json!({
        "name": stable,
        "services": {
            "web": {
                "image": APP_IMAGE,
                "depends_on": {"cache": {"condition": "service_started", "required": true}},
                "networks": {"default": null}
            },
            "cache": {"image": CACHE_IMAGE, "networks": {"default": null}}
        },
        "networks": {"default": {"name": format!("{stable}_default")}}
    });
    let mut compose = compose_spec(&mut bench, project, web, &bundle, 30);
    compose.environment_id = Some(env);
    compose.database_networks = vec![db.database_id];
    let (result, stages) = bench.deploy(&compose).await;
    result.unwrap_or_else(|e| panic!("compose : {e} ({stages:?})"));
    let cache = service_container(&bench, &stable, "cache").await.unwrap();
    assert!(networks_of(&cache).await.contains(&network));
    let exposed = format!("ciphera-d-{}", compose.deployment_id);
    let web_id = service_container(&bench, &exposed, "web").await.unwrap();
    assert!(networks_of(&web_id).await.contains(&network));
    assert_eq!(reaches(&web_id, &host), (true, true));

    // L'invariant de la base (`EnsureDatabase` lie) les garde tous.
    ensure_database(&dbs, &db).await;
    assert!(networks_of(&cache).await.contains(&network));
    assert!(networks_of(&web_id).await.contains(&network));
    remove_database(&dbs, &db).await;
}

/// `staging` du meme projet, sur le meme noeud, sans lien : ni le nom de
/// la base ni sa connexion ne lui sont accessibles.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel : job agent-docker de la CI"]
async fn other_environment_cannot_reach_the_database() {
    pull(APP_IMAGE).await;
    let mut bench = Bench::new();
    let (project, web) = (ProjectId::new(), ServiceId::new());
    let (production, staging) = (EnvironmentId::new(), EnvironmentId::new());
    bench.networks.push(docker::project_network(project));
    bench
        .deployer
        .apply_routes(vec![route("app.example.test", web)])
        .await
        .unwrap();
    let dbs = databases(&bench);
    let db = linked_database(project, production);
    let host = shared::databases::host(&db.name);
    assert_eq!(
        ensure_database(&dbs, &db).await,
        proto::DatabaseState::Running
    );
    let mut other = app(project, web, APP_IMAGE, 30);
    other.environment_id = Some(staging);
    let name = format!("ciphera-d-{}", other.deployment_id);
    bench.containers.push(name.clone());
    let (result, stages) = bench.deploy(&other).await;
    result.unwrap_or_else(|e| panic!("staging : {e} ({stages:?})"));
    assert_eq!(networks_of(&name).await, [docker::project_network(project)]);
    // Temoin : `getent` et `nc` marchent dans l'image (son propre alias et
    // son port 80 repondent) ; l'echec suivant vient donc du reseau.
    let ok = |args: &[&str]| {
        std::process::Command::new("docker")
            .args(args)
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(ok(&["exec", &name, "getent", "hosts", "web.internal"]));
    assert!(ok(&[
        "exec",
        &name,
        "nc",
        "-z",
        "-w",
        "3",
        "web.internal",
        "80"
    ]));
    assert_eq!(reaches(&name, &host), (false, false));
    remove_database(&dbs, &db).await;
}

/// Delien : un `EnsureDatabase` sans lien detache l'application en marche,
/// sans redeploiement ; la connexion echoue aussitot.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel : job agent-docker de la CI"]
async fn unlink_disconnects_app_containers() {
    pull(APP_IMAGE).await;
    let mut bench = Bench::new();
    let (project, web, env) = (ProjectId::new(), ServiceId::new(), EnvironmentId::new());
    bench.networks.push(docker::project_network(project));
    bench
        .deployer
        .apply_routes(vec![route("app.example.test", web)])
        .await
        .unwrap();
    let dbs = databases(&bench);
    let mut db = linked_database(project, env);
    let network = docker::database_network(db.database_id);
    let host = shared::databases::host(&db.name);
    assert_eq!(
        ensure_database(&dbs, &db).await,
        proto::DatabaseState::Running
    );
    let mut linked = app(project, web, APP_IMAGE, 30);
    linked.environment_id = Some(env);
    linked.database_networks = vec![db.database_id];
    let name = format!("ciphera-d-{}", linked.deployment_id);
    bench.containers.push(name.clone());
    let (result, stages) = bench.deploy(&linked).await;
    result.unwrap_or_else(|e| panic!("application : {e} ({stages:?})"));
    assert_eq!(reaches(&name, &host), (true, true));

    db.link = None;
    assert_eq!(
        ensure_database(&dbs, &db).await,
        proto::DatabaseState::Running
    );
    assert!(!networks_of(&name).await.contains(&network));
    assert_eq!(reaches(&name, &host), (false, false));
    // Toujours en marche : aucun redeploiement.
    let api = Docker::connect_with_socket_defaults().unwrap();
    let info = api.inspect_container(&name, None).await.unwrap();
    assert_eq!(info.state.and_then(|s| s.running), Some(true));
    remove_database(&dbs, &db).await;
}

/// Branchement au reseau d'une base impossible (base supprimee entre la
/// verification et la creation) : `run` echoue et retire le conteneur cree.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "Docker reel : job agent-docker de la CI"]
async fn failed_database_join_removes_the_created_container() {
    pull(APP_IMAGE).await;
    let mut bench = Bench::new();
    let project = ProjectId::new();
    let network = docker::project_network(project);
    bench.networks.push(network.clone());
    bench.docker.ensure_network(&network).await.unwrap();
    let deployment = DeploymentId::new();
    let name = format!("ciphera-d-{deployment}");
    bench.containers.push(name.clone());
    let spec = docker::ContainerSpec::app(deployment, project, &ImageRef(APP_IMAGE.into()), vec![])
        .with_database_networks(&[shared::ids::DatabaseId::new()]);
    assert!(bench.docker.run(&spec).await.is_err());
    let api = Docker::connect_with_socket_defaults().unwrap();
    assert!(
        api.inspect_container(&name, None).await.is_err(),
        "conteneur retire"
    );
}
