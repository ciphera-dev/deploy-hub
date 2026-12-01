//! Metriques du noeud mesurees toutes les 10 s dans un emplacement « derniere
//! valeur » (horloge tokio en pause : aucun temps reel ecoule).

mod common;

use std::sync::Arc;
use std::time::Duration;

use ciphera_agent::deploy::compose::COMPOSE_SERVICE_LABEL;
use ciphera_agent::docker::{
    COMPOSE_LABEL, ContainerId, DEPLOYMENT_LABEL, Health, PROJECT_LABEL, ROLE_LABEL,
};
use ciphera_agent::metrics;
use ciphera_agent::state::StateDb;
use common::{FakeDocker, TempPath};
use proto::{ComponentMetrics, ContainerMetrics, ImageRef, NodeMetrics, RunningDeployment};
use shared::ids::{DeploymentId, ServiceId};
use tokio::sync::watch;

/// Etat local vide (fichier temporaire supprime avec la garde).
fn db() -> (TempPath, StateDb) {
    let path = TempPath::new("ciphera-agent-metrics");
    let db = StateDb::open(&path.0).unwrap();
    (path, db)
}

/// Nouvelle mesure depuis la derniere lecture ?
fn fresh(rx: &mut watch::Receiver<Option<NodeMetrics>>) -> bool {
    if !rx.has_changed().unwrap() {
        return false;
    }
    assert_eq!(*rx.borrow_and_update(), Some(common::metrics()));
    true
}

#[tokio::test(start_paused = true)]
async fn metrics_emitted_every_10s() {
    assert_eq!(metrics::INTERVAL, Duration::from_secs(10));
    let (tx, mut rx) = metrics::slot();
    let (_path, db) = db();
    let task = tokio::spawn(metrics::run(Arc::new(FakeDocker::default()), db, tx));

    tokio::time::sleep(Duration::from_secs(9)).await;
    assert!(!fresh(&mut rx), "rien avant 10 s");
    tokio::time::sleep(Duration::from_secs(2)).await; // 11 s
    assert!(fresh(&mut rx));
    tokio::time::sleep(Duration::from_secs(8)).await; // 19 s
    assert!(!fresh(&mut rx));
    tokio::time::sleep(Duration::from_secs(2)).await; // 21 s
    assert!(fresh(&mut rx));
    for _ in 0..18 {
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(fresh(&mut rx), "une mesure par periode");
    }
    task.abort();
}

/// Hors connexion, rien ne s'accumule : apres N periodes sans lecture, une
/// seule valeur attend (la plus recente).
#[tokio::test(start_paused = true)]
async fn missed_ticks_collapse_into_the_latest_sample() {
    let (tx, mut rx) = metrics::slot();
    let (_path, db) = db();
    let task = tokio::spawn(metrics::run(Arc::new(FakeDocker::default()), db, tx));
    tokio::time::sleep(metrics::INTERVAL * 10 + Duration::from_secs(1)).await;
    assert!(fresh(&mut rx), "la derniere mesure");
    assert!(!fresh(&mut rx), "une seule, pas dix");
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn sample_once_replaces_the_latest_value() {
    let (tx, mut rx) = metrics::slot();
    assert_eq!(*rx.borrow(), None, "aucune mesure au depart");
    let (_path, db) = db();
    metrics::sample_once(&FakeDocker::default(), &db, &tx).await;
    assert!(fresh(&mut rx));
}

/// Chaque mesure porte le conteneur servi de chaque service : CPU et
/// memoire s'il tourne, `running: false` s'il est arrete ou disparu hors du
/// panneau. Les deploiements non servis ne sont pas mesures.
#[tokio::test(start_paused = true)]
async fn metrics_include_each_serving_container() {
    let (_path, db) = db();
    let docker = FakeDocker::default();
    let mut serving = Vec::new();
    for (container, health) in [
        ("up", Some(Health::Healthy)),
        ("down", Some(Health::Stopped)),
        ("gone", None),
        ("old", Some(Health::Running)),
    ] {
        let d = RunningDeployment {
            deployment_id: DeploymentId::new(),
            service_id: ServiceId::new(),
            image: ImageRef("ghcr.io/acme/app:1".into()),
            healthy: true,
            serving: false,
            runs_as_root: false,
        };
        db.put_deployment(&d, &ContainerId(container.into()))
            .unwrap();
        if container != "old" {
            db.set_serving(d.deployment_id).unwrap();
            serving.push((container, d));
        }
        if let Some(h) = health {
            docker.set_health(container, h);
        }
    }
    docker.set_usage("up", 42.5, 128 << 20);

    let (tx, rx) = metrics::slot();
    metrics::sample_once(&docker, &db, &tx).await;
    let sample = rx.borrow().clone().expect("mesure");
    let mut got = sample.containers.clone();
    got.sort_by_key(|c| c.deployment_id.to_string());
    let mut want: Vec<ContainerMetrics> = serving
        .iter()
        .map(|(container, d)| ContainerMetrics {
            deployment_id: d.deployment_id,
            service_id: d.service_id,
            cpu_percent: if *container == "up" { 42.5 } else { 0.0 },
            mem_used_bytes: if *container == "up" { 128 << 20 } else { 0 },
            running: *container == "up",
        })
        .collect();
    want.sort_by_key(|c| c.deployment_id.to_string());
    assert_eq!(got, want);
    assert_eq!(
        NodeMetrics {
            containers: Vec::new(),
            ..sample
        },
        common::metrics()
    );
}

/// Projet Compose servi : ses autres services (postgres, redis) sont
/// mesures avec leur nom Compose, arretes compris ; ceux d'un autre projet,
/// les conteneurs techniques et le conteneur servi lui-meme non.
#[tokio::test(start_paused = true)]
async fn metrics_include_the_other_compose_services_of_a_served_project() {
    let (_path, db) = db();
    let docker = FakeDocker::default();
    let d = RunningDeployment {
        deployment_id: DeploymentId::new(),
        service_id: ServiceId::new(),
        image: ImageRef("ghcr.io/acme/app:1".into()),
        healthy: true,
        serving: false,
        runs_as_root: false,
    };
    db.put_deployment(&d, &ContainerId("web-id".into()))
        .unwrap();
    db.set_serving(d.deployment_id).unwrap();
    docker.set_health("web-id", Health::Healthy);
    let dep = d.deployment_id.to_string();
    let stack = |svc: &'static str| {
        [
            (COMPOSE_LABEL, "ciphera-e-stack"),
            (PROJECT_LABEL, "p1"),
            (COMPOSE_SERVICE_LABEL, svc),
            (ROLE_LABEL, ""),
            (DEPLOYMENT_LABEL, ""),
        ]
    };
    let web = [
        (COMPOSE_LABEL, "ciphera-e-stack"),
        (PROJECT_LABEL, "p1"),
        (COMPOSE_SERVICE_LABEL, "web"),
        (ROLE_LABEL, ""),
        (DEPLOYMENT_LABEL, dep.as_str()),
    ];
    docker.add_container("web-id", "ciphera-e-stack-web-1", &web, None);
    docker.add_container(
        "db-id",
        "ciphera-e-stack-postgres-1",
        &stack("postgres"),
        None,
    );
    docker.add_container("cache-id", "ciphera-e-stack-redis-1", &stack("redis"), None);
    docker.set_running("cache-id", false);
    // Autre projet Compose, conteneur technique : jamais mesures.
    docker.add_container(
        "other-id",
        "ciphera-e-other-db-1",
        &[
            (COMPOSE_LABEL, "ciphera-e-other"),
            (PROJECT_LABEL, "p2"),
            (COMPOSE_SERVICE_LABEL, "db"),
        ],
        None,
    );
    docker.add_container(
        "prep-id",
        "ciphera-prepare",
        &[
            (COMPOSE_LABEL, "ciphera-e-stack"),
            (PROJECT_LABEL, "p1"),
            (COMPOSE_SERVICE_LABEL, "init"),
            (ROLE_LABEL, "prepare"),
        ],
        None,
    );
    docker.set_usage("web-id", 10.0, 32 << 20);
    docker.set_usage("db-id", 55.5, 512 << 20);
    docker.set_usage("other-id", 99.0, 1 << 30);

    let (tx, rx) = metrics::slot();
    metrics::sample_once(&docker, &db, &tx).await;
    let sample = rx.borrow().clone().expect("mesure");
    assert_eq!(
        sample.containers.len(),
        1,
        "conteneur servi seul dans containers"
    );
    assert_eq!(
        sample.components,
        vec![
            ComponentMetrics {
                deployment_id: d.deployment_id,
                service_id: d.service_id,
                name: "postgres".into(),
                cpu_percent: Some(55.5),
                mem_used_bytes: Some(512 << 20),
                running: true,
            },
            ComponentMetrics {
                deployment_id: d.deployment_id,
                service_id: d.service_id,
                name: "redis".into(),
                cpu_percent: Some(0.0),
                mem_used_bytes: Some(0),
                running: false,
            },
        ]
    );
}

/// Deploiement d'image (hors Compose) : aucun autre conteneur.
#[tokio::test(start_paused = true)]
async fn plain_image_deployments_have_no_components() {
    let (_path, db) = db();
    let docker = FakeDocker::default();
    let d = RunningDeployment {
        deployment_id: DeploymentId::new(),
        service_id: ServiceId::new(),
        image: ImageRef("ghcr.io/acme/app:1".into()),
        healthy: true,
        serving: false,
        runs_as_root: false,
    };
    db.put_deployment(&d, &ContainerId("app-id".into()))
        .unwrap();
    db.set_serving(d.deployment_id).unwrap();
    docker.add_container(
        "app-id",
        "ciphera-app",
        &[(PROJECT_LABEL, "p1"), (COMPOSE_LABEL, "")],
        None,
    );
    docker.add_container(
        "x-id",
        "ciphera-x",
        &[
            (PROJECT_LABEL, "p1"),
            (COMPOSE_LABEL, ""),
            (COMPOSE_SERVICE_LABEL, "x"),
        ],
        None,
    );
    let (tx, rx) = metrics::slot();
    metrics::sample_once(&docker, &db, &tx).await;
    assert!(rx.borrow().as_ref().unwrap().components.is_empty());
}

#[tokio::test(start_paused = true)]
async fn metrics_stop_when_nobody_reads_them() {
    let (tx, rx) = metrics::slot();
    let (_path, db) = db();
    let task = tokio::spawn(metrics::run(Arc::new(FakeDocker::default()), db, tx));
    drop(rx);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(task.is_finished());
}

/// Docker qui ne repond plus : la mesure abandonne apres
/// `metrics::SAMPLE_BUDGET` (aucune valeur) au lieu d'attendre sans fin,
/// et la boucle de mesure continue.
#[tokio::test(start_paused = true)]
async fn hung_docker_does_not_block_sampling() {
    let (tx, rx) = metrics::slot();
    let (_path, db) = db();
    let docker = FakeDocker::default();
    docker.hang.store(true, std::sync::atomic::Ordering::SeqCst);
    let sampled = tokio::time::timeout(
        metrics::SAMPLE_BUDGET + Duration::from_secs(1),
        metrics::sample_once(&docker, &db, &tx),
    )
    .await;
    assert!(sampled.is_ok(), "mesure abandonnee apres le delai");
    assert_eq!(*rx.borrow(), None, "aucune valeur inventee");
}

/// Deploiement servi `n` (service a lui), conteneur `c{n}` en bonne sante.
fn serve(db: &StateDb, docker: &FakeDocker, n: usize) -> RunningDeployment {
    let d = RunningDeployment {
        deployment_id: DeploymentId::new(),
        service_id: ServiceId::new(),
        image: ImageRef("ghcr.io/acme/app:1".into()),
        healthy: true,
        serving: false,
        runs_as_root: false,
    };
    let id = format!("c{n}");
    db.put_deployment(&d, &ContainerId(id.clone())).unwrap();
    db.set_serving(d.deployment_id).unwrap();
    docker.set_health(&id, Health::Healthy);
    docker.set_usage(&id, 5.0, 64 << 20);
    d
}

/// Projet Compose redeploye : l'ancien conteneur expose (garde pour le
/// retour arriere, arrete) et le nouveau en cours de deploiement portent
/// `DEPLOYMENT_LABEL` ; ce ne sont pas des services du projet.
#[tokio::test(start_paused = true)]
async fn exposed_containers_of_other_deployments_are_not_components() {
    let (_path, db) = db();
    let docker = FakeDocker::default();
    let d = serve(&db, &docker, 0);
    let labels = |svc: &'static str, deployment: &str| -> Vec<(&'static str, String)> {
        vec![
            (COMPOSE_LABEL, "ciphera-e-stack".into()),
            (PROJECT_LABEL, "p1".into()),
            (COMPOSE_SERVICE_LABEL, svc.into()),
            (ROLE_LABEL, String::new()),
            (DEPLOYMENT_LABEL, deployment.to_string()),
        ]
    };
    let add = |id: &str, l: Vec<(&'static str, String)>| {
        let l: Vec<(&str, &str)> = l.iter().map(|(k, v)| (*k, v.as_str())).collect();
        docker.add_container(id, id, &l, None);
    };
    add("c0", labels("web", &d.deployment_id.to_string()));
    add("db-id", labels("postgres", ""));
    // Ancien `web` arrete, et nouveau `web` d'un deploiement en cours.
    add("old-web", labels("web", &DeploymentId::new().to_string()));
    docker.set_running("old-web", false);
    add("next-web", labels("web", &DeploymentId::new().to_string()));

    let (tx, rx) = metrics::slot();
    metrics::sample_once(&docker, &db, &tx).await;
    let sample = rx.borrow().clone().expect("mesure");
    let names: Vec<&str> = sample.components.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["postgres"]);
    assert_eq!(sample.containers.len(), 1);
}

/// Dix conteneurs servis dont la lecture prend 2 s chacune (Docker attend
/// un second echantillon) : lus `PARALLEL` a la fois, la mesure prend 4 s,
/// pas 20, et la cadence de 10 s est tenue.
#[tokio::test(start_paused = true)]
async fn slow_container_reads_run_in_parallel() {
    const { assert!(metrics::PARALLEL >= 5) };
    let (_path, db) = db();
    let docker = FakeDocker::default();
    for n in 0..10 {
        serve(&db, &docker, n);
    }
    *docker.usage_delay.lock().unwrap() = Duration::from_secs(2);
    let (tx, rx) = metrics::slot();
    let start = tokio::time::Instant::now();
    metrics::sample_once(&docker, &db, &tx).await;
    assert!(
        start.elapsed() <= Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    let sample = rx.borrow().clone().expect("mesure");
    assert_eq!(sample.containers.len(), 10);
    assert!(sample.containers.iter().all(|c| c.cpu_percent == 5.0));
}

/// Lectures trop lentes : la mesure part a `SAMPLE_BUDGET`, sans faux 0 :
/// conteneur servi omis (aucune conclusion), service Compose en marche sans
/// consommation (`None`), service arrete a 0.
#[tokio::test(start_paused = true)]
async fn a_sample_never_exceeds_its_budget_nor_reports_a_false_zero() {
    let (_path, db) = db();
    let docker = FakeDocker::default();
    let d = serve(&db, &docker, 0);
    let dep = d.deployment_id.to_string();
    let stack = |svc: &'static str, deployment: &str| -> Vec<(&'static str, String)> {
        vec![
            (COMPOSE_LABEL, "ciphera-e-stack".into()),
            (PROJECT_LABEL, "p1".into()),
            (COMPOSE_SERVICE_LABEL, svc.into()),
            (DEPLOYMENT_LABEL, deployment.to_string()),
        ]
    };
    for (id, labels) in [
        ("c0", stack("web", &dep)),
        ("db-id", stack("postgres", "")),
        ("cache-id", stack("redis", "")),
    ] {
        let l: Vec<(&str, &str)> = labels.iter().map(|(k, v)| (*k, v.as_str())).collect();
        docker.add_container(id, id, &l, None);
    }
    docker.set_running("cache-id", false);
    for n in 1..3 {
        serve(&db, &docker, n);
    }
    *docker.usage_delay.lock().unwrap() = Duration::from_secs(60);
    let (tx, rx) = metrics::slot();
    let start = tokio::time::Instant::now();
    metrics::sample_once(&docker, &db, &tx).await;
    assert!(start.elapsed() <= metrics::SAMPLE_BUDGET + Duration::from_millis(10));
    let sample = rx.borrow().clone().expect("mesure envoyee quand meme");
    assert!(sample.containers.is_empty(), "{:?}", sample.containers);
    let got: Vec<_> = sample
        .components
        .iter()
        .map(|c| (c.name.as_str(), c.running, c.cpu_percent, c.mem_used_bytes))
        .collect();
    assert_eq!(
        got,
        [
            ("postgres", true, None, None),
            ("redis", false, Some(0.0), Some(0))
        ]
    );
}

/// Plus de conteneurs que le budget ne permet d'en lire : la file commence a
/// un rang different a chaque mesure, ce ne sont pas toujours les memes qui
/// manquent ; les resultats restent dans l'ordre des deploiements.
#[tokio::test(start_paused = true)]
async fn reads_start_at_a_rotating_rank() {
    let (_path, db) = db();
    let docker = FakeDocker::default();
    let mut services = Vec::new();
    for n in 0..20 {
        services.push(serve(&db, &docker, n).service_id);
    }
    // 8 lectures a la fois, 5 s chacune : 8 lues par mesure, les autres
    // hors budget.
    *docker.usage_delay.lock().unwrap() = Duration::from_secs(5);
    let (tx, rx) = metrics::slot();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..3 {
        metrics::sample_once(&docker, &db, &tx).await;
        let sample = rx.borrow().clone().expect("mesure");
        assert_eq!(sample.containers.len(), metrics::PARALLEL);
        let rank: Vec<usize> = sample
            .containers
            .iter()
            .map(|c| services.iter().position(|s| *s == c.service_id).unwrap())
            .collect();
        let mut sorted = rank.clone();
        sorted.sort_unstable();
        let serving = db.serving().unwrap();
        let order: Vec<usize> = serving
            .iter()
            .filter_map(|r| {
                rank.iter()
                    .position(|&i| services[i] == r.deployment.service_id)
            })
            .collect();
        let mut expected = order.clone();
        expected.sort_unstable();
        assert_eq!(order, expected, "ordre des deploiements garde");
        seen.extend(rank);
    }
    assert!(seen.len() > metrics::PARALLEL, "{seen:?}");
}
