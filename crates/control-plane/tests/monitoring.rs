//! Page Monitoring : `GET /api/metrics` (series brutes et horaires, debit
//! reseau calcule avec remise a zero des compteurs, conteneurs servis et
//! autres services Compose, mesures perimees, serveur ou projet inconnu)
//! et flux en direct `GET /api/ws/metrics` (une mesure recue = un
//! message, fermeture propre, acces retire).

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::api::{Req, call};
use control_plane::app::build_router;
use control_plane::auth::password;
use control_plane::domain::deployments::orchestrator;
use control_plane::domain::metrics;
use control_plane::domain::monitoring::live;
use control_plane::state::{AppState, Clock};
use futures_util::{SinkExt, StreamExt};
use proto::{AgentToControl, ComponentMetrics, ContainerMetrics, NodeMetrics};
use serde_json::{Value, json};
use shared::ids::{DeploymentId, ServerId, ServiceId};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use uuid::Uuid;

const PASSWORD: &str = "correct horse battery staple";
const HOUR: f64 = 3600.0;

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

async fn server(state: &AppState, name: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO servers (id, name, kind, cert_fingerprint) VALUES ($1, $2, \
         CASE WHEN EXISTS (SELECT 1 FROM servers) THEN 'remote' ELSE 'local' END, $1::text)",
    )
    .bind(id)
    .bind(name)
    .execute(&state.db)
    .await
    .unwrap();
    id
}

/// Projet `name`, son service `web` et son deploiement servi sur `server` :
/// (projet, deploiement, service).
async fn project(state: &AppState, server: Uuid, name: &str) -> (Uuid, DeploymentId, ServiceId) {
    let (project, env, service, deployment) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    sqlx::query(
        "INSERT INTO projects (id, name, source_kind, image_ref) \
         VALUES ($1, $2, 'image', 'ghcr.io/acme/app:1')",
    )
    .bind(project)
    .bind(name)
    .execute(&state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO environments (id, project_id, name) VALUES ($1, $2, 'production')")
        .bind(env)
        .bind(project)
        .execute(&state.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO services (id, environment_id, name) VALUES ($1, $2, 'web')")
        .bind(service)
        .bind(env)
        .execute(&state.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO deployments (id, project_id, environment_id, server_id, status, trigger, \
         image, created_at, started_at, finished_at) \
         VALUES ($1, $2, $3, $4, 'success', 'manual', 'ghcr.io/acme/app:1', now(), now(), now())",
    )
    .bind(deployment)
    .bind(project)
    .bind(env)
    .bind(server)
    .execute(&state.db)
    .await
    .unwrap();
    (project, DeploymentId(deployment), ServiceId(service))
}

fn sample(cpu: f32, rx: u64, tx: u64) -> NodeMetrics {
    NodeMetrics {
        cpu_percent: cpu,
        mem_used_bytes: 1 << 30,
        mem_total_bytes: 4 << 30,
        disk_used_bytes: 10 << 30,
        disk_total_bytes: 40 << 30,
        net_rx_bytes: rx,
        net_tx_bytes: tx,
        containers: Vec::new(),
        components: Vec::new(),
    }
}

/// Mesure avec le conteneur servi et deux services Compose du projet.
fn with_stack(mut m: NodeMetrics, (_, d, s): (Uuid, DeploymentId, ServiceId)) -> NodeMetrics {
    m.containers.push(ContainerMetrics {
        deployment_id: d,
        service_id: s,
        cpu_percent: 12.5,
        mem_used_bytes: 128 << 20,
        running: true,
    });
    for (name, cpu, running) in [("postgres", 40.0, true), ("redis", 0.0, false)] {
        m.components.push(ComponentMetrics {
            deployment_id: d,
            service_id: s,
            name: name.into(),
            cpu_percent: Some(cpu),
            mem_used_bytes: Some(if running { 512 << 20 } else { 0 }),
            running,
        });
    }
    m
}

async fn login(state: &AppState, role: &str) -> String {
    let email = format!("{role}-{}@example.com", Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) \
         VALUES ($1, $2, $3, $4, 'Test', now())",
    )
    .bind(Uuid::new_v4())
    .bind(&email)
    .bind(password::hash(PASSWORD).unwrap())
    .bind(role)
    .execute(&state.db)
    .await
    .unwrap();
    let r = call(
        state,
        "POST",
        "/api/auth/login",
        Req {
            body: Some(json!({ "email": email, "password": PASSWORD })),
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    r.token()
}

async fn get(state: &AppState, cookie: &str, path: &str) -> (u16, Value) {
    let r = call(
        state,
        "GET",
        path,
        Req {
            cookie: Some(cookie),
            ..Req::default()
        },
    )
    .await;
    if r.status == 200 {
        assert_eq!(r.cache_control.as_deref(), Some("no-store"));
    }
    (r.status, r.json())
}

#[tokio::test]
async fn raw_series_compute_network_rates_and_list_every_container() {
    let (state, _pg) = common::state().await;
    let srv = server(&state, "edge-1").await;
    let shop = project(&state, srv, "shop").await;
    let other = project(&state, srv, "blog").await;
    let t = now();
    // Compteurs cumules ; le serveur redemarre avant la troisieme mesure.
    for (age, cpu, rx) in [
        (120.0, 10.0, 1_000_000),
        (90.0, 20.0, 1_003_000),
        (60.0, 30.0, 500),
        (30.0, 40.0, 3_500),
    ] {
        let m = with_stack(sample(cpu, rx, rx / 10), shop);
        assert!(metrics::record(&state.db, srv, &m, t - age).await.unwrap());
    }
    let viewer = login(&state, "viewer").await;

    let (status, body) = get(&state, &viewer, "/api/metrics?range=15m").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["server"]["id"], srv.to_string(), "premier serveur");
    assert_eq!(body["servers"].as_array().unwrap().len(), 1);
    assert_eq!(body["resolution"], "raw");
    assert_eq!(body["step_secs"], 30);
    assert_eq!(body["live_interval_secs"], 10);
    assert_eq!(body["stale_after_secs"], 120);
    let points = body["points"].as_array().unwrap();
    let cpu: Vec<f64> = points
        .iter()
        .map(|p| p["cpu_percent"].as_f64().unwrap())
        .collect();
    assert_eq!(cpu, [10.0, 20.0, 30.0, 40.0]);
    let rx: Vec<Value> = points.iter().map(|p| p["net_rx_bps"].clone()).collect();
    assert_eq!(rx, [Value::Null, json!(100.0), Value::Null, json!(100.0)]);
    assert_eq!(points[1]["net_tx_bps"], json!(10.0));
    assert_eq!(points[0]["mem_percent"], json!(25.0));
    assert_eq!(body["fresh"], true);
    assert_eq!(body["current"]["cpu_percent"], json!(40.0));
    assert_eq!(body["current"]["net_rx_bps"], json!(100.0));
    let last = body["last_at"].as_i64().unwrap();
    assert!((last as f64 / 1000.0 - (t - 30.0)).abs() < 1.0);

    // Conteneurs de la derniere mesure, les plus gourmands d'abord.
    let names: Vec<(&str, &str, &str)> = body["containers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["name"].as_str().unwrap(),
                c["role"].as_str().unwrap(),
                c["project_name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        names,
        [
            ("postgres", "component", "shop"),
            ("web", "served", "shop"),
            ("redis", "component", "shop")
        ]
    );
    assert_eq!(body["containers"][2]["running"], false);
    assert_eq!(body["containers"][0]["service_name"], "web");

    // Filtre projet : aucun conteneur du blog dans cette mesure.
    let (status, body) = get(
        &state,
        &viewer,
        &format!("/api/metrics?server={srv}&project={}", other.0),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["containers"], json!([]));
    assert_eq!(body["range"], "1h", "periode par defaut");
}

#[tokio::test]
async fn stale_measurements_stay_visible_and_are_flagged() {
    let (state, _pg) = common::state().await;
    let srv = server(&state, "local").await;
    metrics::record(&state.db, srv, &sample(55.0, 1, 1), now() - 1200.0)
        .await
        .unwrap();
    let viewer = login(&state, "viewer").await;
    let (status, body) = get(&state, &viewer, &format!("/api/metrics?server={srv}")).await;
    assert_eq!(status, 200);
    assert_eq!(body["fresh"], false, "plus de mesure depuis 20 min");
    assert_eq!(body["current"]["cpu_percent"], json!(55.0));
    assert_eq!(body["server"]["online"], false, "agent deconnecte");
    assert_eq!(body["points"].as_array().unwrap().len(), 1);
    // Aucune mesure dans les 15 dernieres minutes : serie vide, derniere
    // mesure toujours donnee.
    let (_, body) = get(&state, &viewer, "/api/metrics?range=15m").await;
    assert_eq!(body["points"], json!([]));
    assert!(body["last_at"].is_i64());
}

#[tokio::test]
async fn unknown_server_or_project_is_404_and_bad_parameters_422() {
    let (state, _pg) = common::state().await;
    let viewer = login(&state, "viewer").await;
    // Aucun serveur : reponse vide, pas d'erreur.
    let (status, body) = get(&state, &viewer, "/api/metrics").await;
    assert_eq!(status, 200);
    assert_eq!(body["servers"], json!([]));
    assert!(body.get("server").is_none());
    assert_eq!(body["points"], json!([]));

    let srv = server(&state, "local").await;
    let revoked = server(&state, "old").await;
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1")
        .bind(revoked)
        .execute(&state.db)
        .await
        .unwrap();
    for path in [
        format!("/api/metrics?server={}", Uuid::new_v4()),
        format!("/api/metrics?server={revoked}"),
        "/api/metrics?server=pas-un-uuid".to_string(),
        format!("/api/metrics?server={srv}&project={}", Uuid::new_v4()),
    ] {
        let (status, body) = get(&state, &viewer, &path).await;
        assert_eq!(status, 404, "{path} {body}");
    }
    for path in ["/api/metrics?range=2h", "/api/metrics?nope=1"] {
        let (status, _) = get(&state, &viewer, path).await;
        assert_eq!(status, 422, "{path}");
    }
    let (status, body) = get(&state, &viewer, "/api/metrics").await;
    assert_eq!(status, 200);
    let ids: Vec<&str> = body["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [srv.to_string()], "serveur revoque absent");
    // Sans session : 401.
    let r = call(&state, "GET", "/api/metrics", Req::default()).await;
    assert_eq!(r.status, 401);
}

#[tokio::test]
async fn hourly_series_come_from_the_rollup_with_network_rates() {
    let (state, _pg) = common::state().await;
    let srv = server(&state, "local").await;
    let t = now();
    // Milieu d'une heure il y a 3 jours : trois mesures a 30 s d'ecart.
    let old = (t / HOUR).floor() * HOUR - 72.0 * HOUR + HOUR / 2.0;
    for (i, rx) in [0u64, 6_000, 12_000].into_iter().enumerate() {
        metrics::record(&state.db, srv, &sample(30.0, rx, 0), old + 30.0 * i as f64)
            .await
            .unwrap();
    }
    metrics::rollup(&state.db, t).await.unwrap();
    let (rx, tx): (Option<f64>, Option<f64>) = sqlx::query_as(
        "SELECT net_rx_bps, net_tx_bps FROM node_metrics_hourly WHERE server_id = $1",
    )
    .bind(srv)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(rx, Some(200.0));
    assert_eq!(tx, Some(0.0));
    // Mesure recente, pas encore agregee.
    metrics::record(&state.db, srv, &sample(70.0, 0, 0), t - 60.0)
        .await
        .unwrap();

    let viewer = login(&state, "viewer").await;
    let (status, body) = get(&state, &viewer, "/api/metrics?range=7d").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["resolution"], "hourly");
    assert_eq!(body["step_secs"], 3600);
    let points = body["points"].as_array().unwrap();
    assert_eq!(points.len(), 2, "{points:?}");
    assert_eq!(points[0]["cpu_percent"], json!(30.0));
    assert_eq!(points[0]["net_rx_bps"], json!(200.0));
    assert_eq!(points[1]["cpu_percent"], json!(70.0));
    let (_, body) = get(&state, &viewer, "/api/metrics?range=30d").await;
    assert_eq!(body["step_secs"], 7200);
    assert!(body["points"].as_array().unwrap().len() <= 360);
}

/// Vue d'ensemble et Monitoring lisent la meme mesure : memes valeurs.
#[tokio::test]
async fn overview_and_monitoring_agree() {
    let (state, _pg) = common::state().await;
    let srv = server(&state, "local").await;
    let _agent = state.agents.attach_channel(ServerId(srv));
    let mut m = sample(37.5, 0, 0);
    m.mem_used_bytes = 3 << 30;
    metrics::record(&state.db, srv, &m, now() - 5.0)
        .await
        .unwrap();
    let viewer = login(&state, "viewer").await;
    let (_, overview) = get(&state, &viewer, "/api/overview").await;
    let (_, monitoring) = get(&state, &viewer, "/api/metrics").await;
    let load = &overview["servers"][0];
    assert_eq!(load["cpu_percent"], monitoring["current"]["cpu_percent"]);
    assert_eq!(load["memory_percent"], monitoring["current"]["mem_percent"]);
    assert_eq!(monitoring["current"]["mem_percent"], json!(75.0));
    assert_eq!(monitoring["server"]["online"], true);
}

/// Mesures `MIN_INTERVAL` : une mesure sur trois de l'agent (10 s) est
/// enregistree.
#[tokio::test]
async fn one_agent_sample_out_of_three_is_stored() {
    let (state, _pg) = common::state().await;
    let srv = server(&state, "local").await;
    let t = now() - 300.0;
    let mut stored = 0;
    for i in 0..9 {
        if metrics::record(&state.db, srv, &sample(1.0, 0, 0), t + 10.0 * f64::from(i))
            .await
            .unwrap()
        {
            stored += 1;
        }
    }
    assert_eq!(stored, 3);
}

struct Live {
    state: AppState,
    _pg: common::TestDb,
    addr: SocketAddr,
    server: Uuid,
    stack: (Uuid, DeploymentId, ServiceId),
    /// Secondes ajoutees a l'horloge du plan de controle.
    offset: Arc<AtomicU64>,
}

impl Live {
    async fn new() -> Self {
        let (mut state, pg) = common::state().await;
        let offset = Arc::new(AtomicU64::new(0));
        let shift = offset.clone();
        // Horloge figee au depart, avancee seulement par `agent_sends` : le
        // debit entre deux mesures ne depend pas du temps reel ecoule.
        let start = SystemTime::now();
        state.clock =
            Clock::from_fn(move || start + Duration::from_secs(shift.load(Ordering::SeqCst)));
        let server = server(&state, "local").await;
        let stack = project(&state, server, "shop").await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(state.clone());
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self {
            state,
            _pg: pg,
            addr,
            server,
            stack,
            offset,
        }
    }

    fn origin(&self) -> String {
        format!("https://{}", self.addr)
    }

    async fn ws(&self, server: &str, cookie: &str, origin: Option<&str>) -> Result<Ws, u16> {
        let mut req = format!("ws://{}/api/ws/metrics?server={server}", self.addr)
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "cookie",
            HeaderValue::from_str(&format!("__Host-ciphera_session={cookie}")).unwrap(),
        );
        if let Some(o) = origin {
            req.headers_mut()
                .insert("origin", HeaderValue::from_str(o).unwrap());
        }
        let tcp = TcpStream::connect(self.addr).await.unwrap();
        match tokio_tungstenite::client_async(req, tcp).await {
            Ok((ws, _)) => Ok(Ws(ws)),
            Err(tungstenite::Error::Http(res)) => Err(res.status().as_u16()),
            Err(e) => panic!("poignee de main WebSocket : {e}"),
        }
    }

    /// L'agent `server` envoie `m`, `secs` secondes apres le depart.
    async fn agent_sends(&self, server: Uuid, secs: u64, m: NodeMetrics) {
        self.offset.store(secs, Ordering::SeqCst);
        orchestrator::on_agent_message(&self.state, ServerId(server), AgentToControl::Metrics(m))
            .await;
    }

    /// Flux ouverts tombes a `n` (5 s au plus).
    async fn streams_drop_to(&self, n: usize) {
        for _ in 0..100 {
            if self.state.metrics.streams() == n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("flux encore ouverts : {}", self.state.metrics.streams());
    }
}

struct Ws(tokio_tungstenite::WebSocketStream<TcpStream>);

impl Ws {
    async fn next_json(&mut self) -> Value {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), self.0.next())
                .await
                .expect("message attendu")
                .expect("flux ouvert")
                .expect("message lisible");
            if let Message::Text(t) = msg {
                return serde_json::from_str(&t).unwrap();
            }
        }
    }

    /// Aucun message pendant `ms` millisecondes.
    async fn silent(&mut self, ms: u64) -> bool {
        tokio::time::timeout(Duration::from_millis(ms), self.0.next())
            .await
            .is_err()
    }

    /// Code de la prochaine trame de fermeture (5 s au plus).
    async fn closed_with(&mut self) -> Option<u16> {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), self.0.next())
                .await
                .expect("fermeture attendue")?;
            match msg {
                Ok(Message::Close(frame)) => return frame.map(|f| u16::from(f.code)),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
    }
}

#[tokio::test]
async fn live_stream_pushes_each_sample_of_its_server_and_closes_cleanly() {
    let env = Live::new().await;
    let other = server(&env.state, "edge").await;
    let viewer = login(&env.state, "viewer").await;
    let origin = env.origin();
    let id = env.server.to_string();
    let mut ws = env.ws(&id, &viewer, Some(&origin)).await.unwrap();
    assert_eq!(env.state.metrics.streams(), 1);

    env.agent_sends(env.server, 0, with_stack(sample(25.0, 1_000, 0), env.stack))
        .await;
    let first = ws.next_json().await;
    assert_eq!(first["server_id"], id);
    assert_eq!(first["point"]["cpu_percent"], json!(25.0));
    assert_eq!(first["point"]["net_rx_bps"], Value::Null);
    let names: Vec<&str> = first["containers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["postgres", "web", "redis"]);
    assert_eq!(first["containers"][0]["project_name"], "shop");

    // Mesure d'un autre serveur : pas pour ce flux.
    env.agent_sends(other, 5, sample(99.0, 0, 0)).await;
    assert!(ws.silent(300).await);

    // Mesure suivante 10 s plus tard (non enregistree en base) : diffusee,
    // avec son debit.
    env.agent_sends(env.server, 10, sample(35.0, 3_000, 0))
        .await;
    let second = ws.next_json().await;
    assert_eq!(second["point"]["cpu_percent"], json!(35.0));
    assert_eq!(second["point"]["net_rx_bps"], json!(200.0));
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM node_metrics_raw WHERE server_id = $1")
            .bind(env.server)
            .fetch_one(&env.state.db)
            .await
            .unwrap();
    assert_eq!(stored, 1, "une mesure sur trois en base");

    // Un nouveau flux recoit tout de suite la derniere mesure.
    let mut late = env.ws(&id, &viewer, Some(&origin)).await.unwrap();
    assert_eq!(late.next_json().await["point"]["cpu_percent"], json!(35.0));

    // Fermeture : places rendues.
    let _ = ws.0.close(None).await;
    let _ = late.0.send(Message::Close(None)).await;
    drop(late);
    env.streams_drop_to(0).await;
}

#[tokio::test]
async fn live_stream_checks_origin_server_limits_and_revocation() {
    let env = Live::new().await;
    let origin = env.origin();
    let id = env.server.to_string();
    let viewer = login(&env.state, "viewer").await;
    assert_eq!(env.ws(&id, &viewer, None).await.err(), Some(403));
    assert_eq!(
        env.ws(&id, &viewer, Some("https://evil.example"))
            .await
            .err(),
        Some(403)
    );
    assert_eq!(
        env.ws(&Uuid::new_v4().to_string(), &viewer, Some(&origin))
            .await
            .err(),
        Some(404)
    );
    assert_eq!(env.ws(&id, "nope", Some(&origin)).await.err(), Some(401));

    // Plafond par compte.
    let mut open = Vec::new();
    for _ in 0..live::MAX_STREAMS_PER_USER {
        open.push(env.ws(&id, &viewer, Some(&origin)).await.unwrap());
    }
    assert_eq!(env.ws(&id, &viewer, Some(&origin)).await.err(), Some(429));
    drop(open);
    env.streams_drop_to(0).await;

    // Serveur revoque pendant le flux : fermeture (1008), sans reconnexion.
    let other = server(&env.state, "edge").await.to_string();
    let mut ws = env.ws(&other, &viewer, Some(&origin)).await.unwrap();
    sqlx::query("UPDATE servers SET revoked_at = now() WHERE id = $1::uuid")
        .bind(&other)
        .execute(&env.state.db)
        .await
        .unwrap();
    env.state.access.notify();
    assert_eq!(ws.closed_with().await, Some(1008));
    env.streams_drop_to(0).await;

    // Session supprimee : le flux se ferme (1008).
    let mut ws = env.ws(&id, &viewer, Some(&origin)).await.unwrap();
    sqlx::query("DELETE FROM sessions")
        .execute(&env.state.db)
        .await
        .unwrap();
    env.state.access.notify();
    assert_eq!(ws.closed_with().await, Some(1008));
    env.streams_drop_to(0).await;
}

/// Un agent ne peut pas faire enregistrer les services Compose d'un
/// deploiement d'un autre serveur, ni des noms invalides (vide, plus de 128
/// caracteres, caractere de controle).
#[tokio::test]
async fn foreign_deployments_and_invalid_component_names_are_not_stored() {
    let (state, _pg) = common::state().await;
    let a = server(&state, "edge-a").await;
    let b = server(&state, "edge-b").await;
    let (_, da, sa) = project(&state, a, "shop").await;
    let mut m = sample(10.0, 0, 0);
    let component = |deployment_id, service_id, name: &str| ComponentMetrics {
        deployment_id,
        service_id,
        name: name.into(),
        cpu_percent: Some(1.0),
        mem_used_bytes: Some(1),
        running: true,
    };
    // Envoye par le serveur B pour un deploiement du serveur A : rejete.
    m.components.push(component(da, sa, "postgres"));
    assert!(metrics::record(&state.db, b, &m, now()).await.unwrap());
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM component_metrics_raw")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(stored, 0, "deploiement d'un autre serveur");

    // Serveur A : seul le nom valide est garde.
    let mut m = sample(10.0, 0, 0);
    let long = "x".repeat(129);
    for name in ["", long.as_str(), "re\ndis", "worker"] {
        m.components.push(component(da, sa, name));
    }
    assert!(metrics::record(&state.db, a, &m, now()).await.unwrap());
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM component_metrics_raw")
        .fetch_all(&state.db)
        .await
        .unwrap();
    assert_eq!(names, ["worker"]);
}

/// Service Compose non lu a temps par l'agent : enregistre sans
/// consommation, rendu `null` (jamais 0) et classe apres les mesures.
#[tokio::test]
async fn components_without_usage_are_null_and_listed_last() {
    let (state, _pg) = common::state().await;
    let srv = server(&state, "edge-1").await;
    let shop = project(&state, srv, "shop").await;
    let mut m = with_stack(sample(10.0, 0, 0), shop);
    m.components.push(ComponentMetrics {
        deployment_id: shop.1,
        service_id: shop.2,
        name: "worker".into(),
        cpu_percent: None,
        mem_used_bytes: None,
        running: true,
    });
    assert!(metrics::record(&state.db, srv, &m, now()).await.unwrap());
    let viewer = login(&state, "viewer").await;
    let (status, body) = get(&state, &viewer, "/api/metrics?range=15m").await;
    assert_eq!(status, 200, "{body}");
    let list = body["containers"].as_array().unwrap();
    let last = list.last().unwrap();
    assert_eq!(last["name"], "worker");
    assert_eq!(last["cpu_percent"], Value::Null);
    assert_eq!(last["mem_used_bytes"], Value::Null);
    assert_eq!(last["running"], true);
    assert_eq!(list[0]["name"], "postgres");
}
