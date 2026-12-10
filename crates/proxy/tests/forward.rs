//! Proxy Pingora de bout en bout (Linux) : un serveur partage par les tests
//! du fichier, chaque test utilisant ses propres noms d'hote.

#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use async_trait::async_trait;
use ciphera_proxy::conn_limit::ConnLimits;
use ciphera_proxy::control::ControlAccess;
use ciphera_proxy::forward::{IoTimeouts, ProxyConfig, TlsAssets, parse_panel_redirect};
use ciphera_proxy::routes::RouteTable;
use pingora::server::{RunArgs, ShutdownSignal, ShutdownSignalWatch};
use proto::{Route, TlsMode};
use shared::ids::ServiceId;

struct Harness {
    http: SocketAddr,
    https: SocketAddr,
    upstream: SocketAddr,
    table: Arc<RouteTable>,
    tls: TlsAssets,
}

/// Le serveur des tests ne s'arrete jamais (fin du processus de test).
struct Never;

#[async_trait]
impl ShutdownSignalWatch for Never {
    async fn recv(&self) -> ShutdownSignal {
        std::future::pending().await
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Amont de test : renvoie l'en-tete de la requete recue dans son corps.
fn start_upstream() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match conn.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    head.len()
                );
                let _ = conn.write_all(reply.as_bytes());
                let _ = conn.write_all(&head);
            });
        }
    });
    addr
}

/// Demarre un proxy sur des ports libres ; renvoie ses adresses HTTP et
/// HTTPS une fois a l'ecoute.
fn start_server(
    table: Arc<RouteTable>,
    tls: &TlsAssets,
    limits: ConnLimits,
) -> (SocketAddr, SocketAddr) {
    start_server_with(table, tls, limits, IoTimeouts::default())
}

fn start_server_with(
    table: Arc<RouteTable>,
    tls: &TlsAssets,
    limits: ConnLimits,
    io: IoTimeouts,
) -> (SocketAddr, SocketAddr) {
    start_server_configured(table, tls, |cfg| {
        cfg.limits = limits;
        cfg.io = io;
    })
}

/// Demarre un proxy dont la configuration de test (panneau
/// `panel.example.com:8443`, redirection des hotes IP active) est d'abord
/// ajustee par `adjust`.
fn start_server_configured(
    table: Arc<RouteTable>,
    tls: &TlsAssets,
    adjust: impl FnOnce(&mut ProxyConfig),
) -> (SocketAddr, SocketAddr) {
    let http: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
    let https: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
    let mut cfg = ProxyConfig {
        http: vec![http.to_string()],
        https: vec![https.to_string()],
        panel_host: Some("panel.example.com".into()),
        panel_port: 8443,
        panel_redirect: true,
        threads: 2,
        limits: ConnLimits::default(),
        io: IoTimeouts::default(),
    };
    adjust(&mut cfg);
    let server =
        ciphera_proxy::build_server(&cfg, table, tls, None, None, ControlAccess::new([])).unwrap();
    thread::spawn(move || {
        server.run(RunArgs {
            shutdown_signal: Box::new(Never),
        })
    });
    for _ in 0..100 {
        if TcpStream::connect(http).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    (http, https)
}

fn harness() -> &'static Harness {
    static H: OnceLock<Harness> = OnceLock::new();
    H.get_or_init(|| {
        let upstream = start_upstream();
        let table = Arc::new(RouteTable::with_loopback_upstreams());
        let tls = TlsAssets::memory();
        let (http, https) = start_server(table.clone(), &tls, ConnLimits::default());
        Harness {
            http,
            https,
            upstream,
            table,
            tls,
        }
    })
}

/// Ajoute des routes a la table partagee (chaque test a ses hotes).
fn add_routes(routes: Vec<Route>) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = LOCK.lock().unwrap();
    let h = harness();
    let mut all: Vec<Route> = h
        .table
        .snapshot()
        .routes()
        .filter(|r| !routes.iter().any(|n| n.host == r.host))
        .cloned()
        .collect();
    all.extend(routes);
    h.table.apply(all).unwrap();
}

fn upstream_route(host: &str) -> Route {
    Route {
        host: host.into(),
        path_prefix: "/".into(),
        upstreams: vec![harness().upstream],
        redirect_to: None,
        tls: TlsMode::Acme,
        service: Some(ServiceId::new()),
        panel_confirmed: false,
    }
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Envoie une requete brute (deja terminee par une ligne vide) et lit la
/// reponse jusqu'a la fermeture.
fn send_raw(raw: &[u8]) -> Response {
    send_raw_within(raw, Duration::from_secs(10))
}

/// Comme `send_raw`, en lisant au plus pendant `wait` (connexion que le
/// proxy garde ouverte, par exemple apres une demande de WebSocket).
fn send_raw_within(raw: &[u8], wait: Duration) -> Response {
    send_to(harness().http, raw, wait)
}

/// Requete brute vers le proxy ecoutant sur `addr`.
fn send_to(addr: SocketAddr, raw: &[u8], wait: Duration) -> Response {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(wait)).unwrap();
    s.write_all(raw).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let split = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("reponse sans en-tete : {:?}", String::from_utf8_lossy(&out)));
    let head = String::from_utf8_lossy(&out[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Response {
        status,
        headers,
        body: out[split + 4..].to_vec(),
    }
}

fn get(host: &str, target: &str, extra: &str) -> Response {
    send_raw(
        format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n")
            .as_bytes(),
    )
}

#[test]
fn unknown_host_404() {
    let r = get("unknown.example.net", "/x?y=1", "");
    assert_eq!(r.status, 404);
    assert!(r.body.len() < 64, "reponse sobre : {}", r.body_text());
    assert!(!r.body_text().to_lowercase().contains("pingora"));
    assert!(
        r.header("server")
            .is_none_or(|s| !s.to_lowercase().contains("pingora"))
    );
}

#[test]
fn redirect_308_preserves_path_and_query() {
    add_routes(vec![Route {
        redirect_to: Some("https://www.redirect.example".into()),
        upstreams: Vec::new(),
        ..upstream_route("redirect.example")
    }]);
    let r = get("redirect.example", "/a/b%20c?x=1&y=two", "");
    assert_eq!(r.status, 308);
    assert_eq!(
        r.header("location"),
        Some("https://www.redirect.example/a/b%20c?x=1&y=two")
    );
    let r = get("REDIRECT.example:80", "/", "");
    assert_eq!(r.status, 308);
    assert_eq!(r.header("location"), Some("https://www.redirect.example/"));
}

#[test]
fn host_header_validated() {
    for host in [
        "bad host",
        "exa_mple.com",
        "a..b",
        "[::1",
        "x.example.com:99999",
        "x.example.com/evil",
    ] {
        assert_eq!(get(host, "/", "").status, 400, "Host: {host}");
    }
    // Host absent (HTTP/1.1), double, ou contredit par la cible absolue.
    let r = send_raw(b"GET / HTTP/1.1\r\nConnection: close\r\n\r\n");
    assert_eq!(r.status, 400);
    let r = send_raw(
        b"GET / HTTP/1.1\r\nHost: a.example.com\r\nHost: b.example.com\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(r.status, 400);
    let r = send_raw(
        b"GET http://b.example.com/ HTTP/1.1\r\nHost: a.example.com\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(r.status, 400);
}

#[test]
fn ip_or_panel_host_without_route_redirects_301_to_the_panel() {
    for (host, want) in [
        ("127.0.0.1", "https://127.0.0.1:8443/setup?step=2"),
        ("203.0.113.7:80", "https://203.0.113.7:8443/setup?step=2"),
        ("[2001:db8::1]", "https://[2001:db8::1]:8443/setup?step=2"),
        (
            "panel.example.com",
            "https://panel.example.com:8443/setup?step=2",
        ),
    ] {
        let r = get(host, "/setup?step=2", "");
        assert_eq!(r.status, 301, "{host}");
        assert_eq!(r.header("location"), Some(want), "{host}");
        assert!(r.body.is_empty(), "{host} : corps vide attendu");
    }
    // Cible sans chemin : redirection vers la racine, l'hote ne peut pas
    // etre prolonge.
    let r = send_raw(b"OPTIONS * HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    assert_eq!(r.status, 301);
    assert_eq!(r.header("location"), Some("https://127.0.0.1:8443/"));
}

/// Plan de controle (reglage par defaut) : un hote IP sans route est
/// toujours renvoye vers l'acces direct du panneau.
#[test]
fn ip_host_still_redirects_on_the_control_plane() {
    assert_eq!(parse_panel_redirect(None), Ok(true), "defaut : on");
    assert_eq!(parse_panel_redirect(Some("on")), Ok(true));
    let r = get("198.51.100.4", "/login?next=%2F", "");
    assert_eq!(r.status, 301);
    assert_eq!(
        r.header("location"),
        Some("https://198.51.100.4:8443/login?next=%2F")
    );
}

/// Noeud (`CIPHERA_PROXY_PANEL_REDIRECT=off`) : aucun panneau a joindre. Un
/// hote IP (ou l'hote du panneau configure) sans route recoit le 404 sobre,
/// sans `Location` ni port du panneau ; les routes restent servies.
#[test]
fn ip_host_gets_bare_404_when_panel_redirect_is_off() {
    assert_eq!(parse_panel_redirect(Some("off")), Ok(false));
    let table = Arc::new(RouteTable::with_loopback_upstreams());
    let tls = TlsAssets::memory();
    let (http, https) = start_server_configured(table.clone(), &tls, |cfg| {
        cfg.panel_redirect = false;
    });
    let host = "app.node.example";
    table.apply(vec![upstream_route(host)]).unwrap();
    let get_at = |h: &str, target: &str| {
        send_to(
            http,
            format!("GET {target} HTTP/1.1\r\nHost: {h}\r\nConnection: close\r\n\r\n").as_bytes(),
            Duration::from_secs(10),
        )
    };
    for h in [
        "203.0.113.7",
        "203.0.113.7:80",
        "[2001:db8::1]",
        "[2001:db8::1]:8080",
        "panel.example.com",
    ] {
        let r = get_at(h, "/setup?step=2");
        assert_eq!(r.status, 404, "{h}");
        assert_eq!(r.header("location"), None, "{h}");
        assert_eq!(r.body_text(), "Not Found\n", "{h}");
        let all = format!("{:?} {}", r.headers, r.body_text());
        assert!(!all.contains("8443"), "{h} : {all}");
    }
    // Meme reponse en HTTPS (SNI du domaine servi, `Host` IP).
    let ck = rcgen::generate_simple_self_signed(vec![host.to_string()]).unwrap();
    let cert_pem = ck.cert.pem();
    tls.certs
        .install(host, &cert_pem, &ck.signing_key.serialize_pem())
        .unwrap();
    let reply = tls_request_at(https, host, "203.0.113.7", cert_pem.as_bytes())
        .expect("poignee de main TLS");
    assert!(reply.starts_with("HTTP/1.1 404"), "{reply}");
    let (head, _) = reply.split_once("\r\n\r\n").unwrap_or((&reply, ""));
    assert!(!head.to_lowercase().contains("location"), "{reply}");
    // Le domaine servi par ce noeud reste transmis a son amont.
    let reply = tls_request_at(https, host, host, cert_pem.as_bytes()).expect("domaine servi");
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
}

/// Toute valeur autre que `on` ou `off` arrete le demarrage, avec le nom de
/// la variable dans le message (jamais un repli silencieux).
#[test]
fn invalid_panel_redirect_value_is_refused() {
    for bad in [
        "yes", "no", "ON", "Off", "1", "0", "true", "false", "of", "on,off",
    ] {
        let err = parse_panel_redirect(Some(bad)).expect_err(bad);
        assert!(
            err.contains("CIPHERA_PROXY_PANEL_REDIRECT"),
            "{bad} : {err}"
        );
        assert!(err.contains("on") && err.contains("off"), "{bad} : {err}");
    }
}

#[test]
fn forwards_to_upstream_with_its_own_forwarded_headers() {
    add_routes(vec![upstream_route("app.forward.example")]);
    let r = get(
        "app.forward.example",
        "/hello?q=1",
        "X-Forwarded-For: 192.0.2.1\r\nForwarded: for=192.0.2.2\r\nX-Real-IP: 192.0.2.3\r\nX-Forwarded-Proto: https\r\n",
    );
    assert_eq!(r.status, 200, "{}", r.body_text());
    let seen = r.body_text().to_lowercase();
    assert!(seen.starts_with("get /hello?q=1 http/1.1\r\n"), "{seen}");
    assert!(seen.contains("host: app.forward.example\r\n"), "{seen}");
    assert!(seen.contains("x-forwarded-for: 127.0.0.1\r\n"), "{seen}");
    assert!(seen.contains("x-forwarded-proto: http\r\n"), "{seen}");
    assert!(
        !seen.contains("192.0.2."),
        "en-tetes du client retires : {seen}"
    );
    assert!(!seen.contains("forwarded: for="), "{seen}");
    assert!(!seen.contains("x-real-ip"), "{seen}");
    assert_eq!(seen.matches("x-forwarded-for").count(), 1, "{seen}");
}

#[test]
fn route_without_healthy_upstream_is_503_and_dead_upstream_502() {
    let dead: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().unwrap();
    add_routes(vec![
        Route {
            upstreams: Vec::new(),
            ..upstream_route("empty.forward.example")
        },
        Route {
            upstreams: vec![dead],
            ..upstream_route("dead.forward.example")
        },
    ]);
    assert_eq!(get("empty.forward.example", "/", "").status, 503);
    assert_eq!(get("dead.forward.example", "/", "").status, 502);
}

#[test]
fn oversized_request_headers_are_refused() {
    add_routes(vec![upstream_route("big.forward.example")]);
    let big = format!("X-Big: {}\r\n", "a".repeat(40 * 1024));
    assert_eq!(get("big.forward.example", "/", &big).status, 431);
}

#[test]
fn tls_listener_without_certificates_fails_handshake_cleanly() {
    use pingora::tls::{ClientConfig, RootCertStore, ServerName, TlsConnector};
    let h = harness();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        shared::tls::install().unwrap();
        let config = ClientConfig::builder()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
        let tcp = tokio::net::TcpStream::connect(h.https).await.unwrap();
        let name = ServerName::try_from("app.forward.example").unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            TlsConnector::from(Arc::new(config)).connect(name, tcp),
        )
        .await
        .expect("echec rapide, sans attente");
        assert!(result.is_err(), "aucun certificat pour ce nom");
    });
    // Le proxy reste disponible.
    assert_eq!(get("unknown.example.net", "/", "").status, 404);
}

#[test]
fn hop_by_hop_headers_are_not_forwarded() {
    add_routes(vec![upstream_route("hop.forward.example")]);
    let r = send_raw(
        b"GET / HTTP/1.1\r\nHost: hop.forward.example\r\nConnection: X-Hop, close\r\nX-Hop: secret\r\nKeep-Alive: timeout=5\r\nProxy-Connection: keep-alive\r\nTE: trailers\r\nTrailer: X-T\r\nProxy-Authorization: Basic Zm9vOmJhcg==\r\nX-Kept: yes\r\n\r\n",
    );
    assert_eq!(r.status, 200, "{}", r.body_text());
    let seen = r.body_text().to_lowercase();
    assert!(seen.contains("x-kept: yes\r\n"), "{seen}");
    for gone in [
        "x-hop",
        "keep-alive: timeout",
        "proxy-connection",
        "te: trailers",
        "trailer:",
        "proxy-authorization",
        "zm9vomjhcg",
    ] {
        assert!(!seen.contains(gone), "{gone} transmis : {seen}");
    }
}

#[test]
fn websocket_upgrade_headers_are_kept() {
    add_routes(vec![upstream_route("ws.forward.example")]);
    let r = send_raw_within(
        b"GET /ws HTTP/1.1\r\nHost: ws.forward.example\r\nConnection: Upgrade, X-Hop\r\nUpgrade: websocket\r\nX-Hop: 1\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
        Duration::from_secs(2),
    );
    assert_eq!(r.status, 200, "{}", r.body_text());
    let seen = r.body_text().to_lowercase();
    assert!(seen.contains("upgrade: websocket\r\n"), "{seen}");
    assert!(seen.contains("connection: upgrade\r\n"), "{seen}");
    assert!(seen.contains("sec-websocket-key: "), "{seen}");
    assert!(!seen.contains("x-hop"), "{seen}");
}

#[test]
fn dot_segments_and_encoded_separators_are_refused_before_routing() {
    add_routes(vec![
        upstream_route("dots.forward.example"),
        Route {
            path_prefix: "/public".into(),
            ..upstream_route("dots2.forward.example")
        },
    ]);
    for target in [
        "/a/../b",
        "/./x",
        "/public/%2e%2e/admin",
        "/public/%2E%2E/admin",
        "/public%2fadmin",
        "/public/..%2Fadmin",
        "/public/%5c..%5cadmin",
    ] {
        assert_eq!(
            get("dots.forward.example", target, "").status,
            400,
            "{target}"
        );
        assert_eq!(
            get("dots2.forward.example", target, "").status,
            400,
            "{target}"
        );
    }
    assert_eq!(
        get("dots.forward.example", "/a.b/c..d/x%20y", "").status,
        200
    );
}

#[test]
fn absolute_form_needs_a_matching_host_in_http_1_1() {
    add_routes(vec![upstream_route("abs.forward.example")]);
    // Sans Host : refuse en HTTP/1.1.
    let r = send_raw(b"GET http://abs.forward.example/x HTTP/1.1\r\nConnection: close\r\n\r\n");
    assert_eq!(r.status, 400);
    // Avec un Host concordant : transmis.
    let r = send_raw(
        b"GET http://abs.forward.example/x HTTP/1.1\r\nHost: abs.forward.example\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(r.status, 200, "{}", r.body_text());
}

#[test]
fn trailing_dot_host_uses_the_route() {
    add_routes(vec![upstream_route("dot.forward.example")]);
    let r = get("dot.forward.example.", "/", "");
    assert_eq!(r.status, 200, "{}", r.body_text());
}

#[test]
fn content_length_with_transfer_encoding_is_not_smuggled() {
    add_routes(vec![upstream_route("smuggle.forward.example")]);
    let r = send_raw(
        b"POST / HTTP/1.1\r\nHost: smuggle.forward.example\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\nGET /admin HTTP/1.1\r\nHost: smuggle.forward.example\r\n\r\n",
    );
    // Pingora suit RFC 9112 6.3 : Transfer-Encoding fait foi, Content-Length
    // est retire ; l'amont voit le meme decoupage que le proxy, et la
    // requete cachee apres le corps n'est pas transmise dans celui-ci.
    assert_eq!(r.status, 200, "{}", r.body_text());
    let seen = r.body_text().to_lowercase();
    assert!(!seen.contains("content-length"), "{seen}");
    assert!(seen.contains("transfer-encoding: chunked\r\n"), "{seen}");
    assert!(!seen.contains("/admin"), "{seen}");
}

#[test]
fn connect_is_405() {
    let r = send_raw(
        b"CONNECT app.forward.example:443 HTTP/1.1\r\nHost: app.forward.example:443\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(r.status, 405);
}

#[test]
fn more_than_100_headers_is_431() {
    add_routes(vec![upstream_route("many.forward.example")]);
    let extra: String = (0..101).map(|i| format!("X-H{i}: 1\r\n")).collect();
    assert_eq!(get("many.forward.example", "/", &extra).status, 431);
    let extra: String = (0..90).map(|i| format!("X-H{i}: 1\r\n")).collect();
    assert_eq!(get("many.forward.example", "/", &extra).status, 200);
}

/// Requete simple sur `addr` : `Some(statut)`, ou `None` si la connexion est
/// fermee sans reponse (connexion refusee par le filtre).
fn try_status(addr: SocketAddr) -> Option<u16> {
    let mut s = TcpStream::connect(addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: unknown.example.net\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let line = String::from_utf8_lossy(&out).into_owned();
    line.split_whitespace().nth(1)?.parse().ok()
}

#[test]
fn per_ip_connections_above_the_cap_are_refused() {
    let limits = ConnLimits {
        max_connections: 1000,
        max_connections_per_ip: 4,
        max_pending_tls: 100,
        first_byte_timeout: Duration::from_secs(30),
        ..ConnLimits::default()
    };
    let (http, _) = start_server(Arc::new(RouteTable::new()), &TlsAssets::memory(), limits);
    // La sonde de demarrage de start_server est deja liberee.
    let mut held: Vec<TcpStream> = Vec::new();
    for _ in 0..50 {
        if try_status(http) == Some(404) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    for _ in 0..4 {
        held.push(TcpStream::connect(http).unwrap());
    }
    thread::sleep(Duration::from_millis(200));
    assert_eq!(try_status(http), None, "cinquieme connexion de la meme IP");
    assert_eq!(try_status(http), None, "toujours refusee");
    // Une connexion fermee libere sa place.
    drop(held.pop());
    let mut freed = None;
    for _ in 0..50 {
        freed = try_status(http);
        if freed.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(freed, Some(404));
    drop(held);
}

#[test]
fn silent_connection_is_closed_after_the_first_byte_timeout() {
    let limits = ConnLimits {
        first_byte_timeout: Duration::from_secs(1),
        ..ConnLimits::default()
    };
    let (http, _) = start_server(Arc::new(RouteTable::new()), &TlsAssets::memory(), limits);
    let mut s = TcpStream::connect(http).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let start = std::time::Instant::now();
    let mut buf = [0u8; 16];
    let n = s.read(&mut buf).unwrap_or(0);
    assert_eq!(n, 0, "fermee sans reponse");
    let waited = start.elapsed();
    assert!(
        waited >= Duration::from_millis(800) && waited < Duration::from_secs(5),
        "{waited:?}"
    );
}

#[test]
fn failed_tls_handshakes_do_not_lock_out_port_80() {
    // Plafond global volontairement bas : 30 poignees de main ratees (non
    // liberees avant 11 s), au-dela du plafond des attentes TLS (16, plus
    // haut que celui des actives), ne doivent pas occuper le port 80.
    let limits = ConnLimits {
        max_connections: 8,
        max_connections_per_ip: 1000,
        max_pending_tls: 16,
        max_pending_tls_per_ip: 1000,
        first_byte_timeout: Duration::from_secs(30),
        ..ConnLimits::default()
    };
    let (http, https) = start_server(Arc::new(RouteTable::new()), &TlsAssets::memory(), limits);
    for _ in 0..30 {
        if let Ok(s) = TcpStream::connect(https) {
            drop(s);
        }
    }
    thread::sleep(Duration::from_millis(300));
    for i in 0..10 {
        assert_eq!(try_status(http), Some(404), "requete {i} sur le port 80");
    }
}

/// Poignee de main TLS (SNI `host`) en ne faisant confiance qu'a `root` ;
/// `GET /` puis la reponse brute, ou l'erreur de la poignee de main.
fn tls_get(host: &str, root: &[u8]) -> Result<String, String> {
    tls_request(host, host, root)
}

/// Comme `tls_get`, avec un SNI (`sni`) et un en-tete `Host` distincts.
fn tls_request(sni: &str, host: &str, root: &[u8]) -> Result<String, String> {
    tls_request_at(harness().https, sni, host, root)
}

/// Comme `tls_request`, vers le proxy ecoutant en HTTPS sur `addr`.
fn tls_request_at(addr: SocketAddr, sni: &str, host: &str, root: &[u8]) -> Result<String, String> {
    use pingora::tls::{ClientConfig, RootCertStore, ServerName, TlsConnector};
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        shared::tls::install().unwrap();
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(root).unwrap())
            .unwrap();
        let config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let name = ServerName::try_from(sni.to_string()).unwrap();
        let mut tls = tokio::time::timeout(
            Duration::from_secs(5),
            TlsConnector::from(Arc::new(config)).connect(name, tcp),
        )
        .await
        .expect("poignee de main rapide")
        .map_err(|e| e.to_string())?;
        tls.write_all(
            format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
        let mut out = Vec::new();
        let _ = tls.read_to_end(&mut out).await;
        Ok(String::from_utf8_lossy(&out).into_owned())
    })
}

#[test]
fn acme_route_redirects_to_https_with_308_once_its_certificate_exists() {
    let host = "secure.forward.example";
    add_routes(vec![upstream_route(host)]);
    // Sans certificat : servie en HTTP.
    assert_eq!(get(host, "/x?y=1", "").status, 200);

    let ck = rcgen::generate_simple_self_signed(vec![host.to_string()]).unwrap();
    let cert_pem = ck.cert.pem();
    harness()
        .tls
        .certs
        .install(host, &cert_pem, &ck.signing_key.serialize_pem())
        .unwrap();

    let r = get(host, "/a/b?x=1&y=two", "");
    assert_eq!(r.status, 308);
    assert_eq!(
        r.header("location"),
        Some("https://secure.forward.example/a/b?x=1&y=two")
    );
    assert!(r.body.is_empty());
    // Les defis restent en HTTP clair (jeton inconnu : transmis a l'amont).
    let r = get(host, "/.well-known/acme-challenge/unknown-token", "");
    assert_eq!(r.status, 200, "{}", r.body_text());
    // Route TlsMode::None : jamais redirigee.
    add_routes(vec![Route {
        tls: TlsMode::None,
        ..upstream_route("plain.forward.example")
    }]);
    assert_eq!(get("plain.forward.example", "/", "").status, 200);

    // 443 : certificat choisi par SNI, requete transmise.
    let reply = tls_get(host, cert_pem.as_bytes()).expect("poignee de main TLS");
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(
        reply.to_lowercase().contains("x-forwarded-proto: https"),
        "{reply}"
    );
    // Autre nom : aucun certificat, refus propre.
    assert!(tls_get("other.forward.example", cert_pem.as_bytes()).is_err());
}

#[test]
fn acme_challenge_is_answered_on_plain_http_only() {
    let h = harness();
    h.tls
        .challenges
        .insert("tok-EN_123", "tok-EN_123.thumbprint".into())
        .unwrap();
    // Tout hote (la validation precede la route).
    let r = get(
        "chal.forward.example",
        "/.well-known/acme-challenge/tok-EN_123",
        "",
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.body_text(), "tok-EN_123.thumbprint");
    let r = get(
        "chal.forward.example",
        "/.well-known/acme-challenge/other",
        "",
    );
    assert_eq!(r.status, 404);
    h.tls.challenges.remove("tok-EN_123");
    let r = get(
        "chal.forward.example",
        "/.well-known/acme-challenge/tok-EN_123",
        "",
    );
    assert_eq!(r.status, 404);
}

/// Route du domaine du panneau, telle que l'agent la transmet (ni service ni
/// redirection ; amont : l'ecoute locale du panneau, ou aucun).
fn panel_route(host: &str, upstreams: Vec<SocketAddr>) -> Route {
    Route {
        host: host.into(),
        path_prefix: "/".into(),
        upstreams,
        redirect_to: None,
        tls: TlsMode::Acme,
        service: None,
        panel_confirmed: false,
    }
}

/// Route du domaine du panneau confirme (acces direct ferme).
fn confirmed_panel_route(host: &str, upstreams: Vec<SocketAddr>) -> Route {
    Route {
        panel_confirmed: true,
        ..panel_route(host, upstreams)
    }
}

/// Serveur a part (la route du panneau change le repli des hotes IP) :
/// adresse HTTPS et `GET` brut en HTTP clair.
fn panel_server(
    table: &Arc<RouteTable>,
    tls: &TlsAssets,
) -> (SocketAddr, impl Fn(&str, &str) -> Response) {
    let (http, https) = start_server(table.clone(), tls, ConnLimits::default());
    let get_at = move |host: &str, target: &str| {
        send_to(
            http,
            format!("GET {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
            Duration::from_secs(10),
        )
    };
    (https, get_at)
}

#[test]
fn panel_route_is_never_served_in_clear_and_keeps_the_ip_fallback_until_confirmed() {
    let table = Arc::new(RouteTable::new());
    let tls = TlsAssets::memory();
    let (_, get_at) = panel_server(&table, &tls);
    let host = "panel.switch.example";

    // Avant le certificat : route sans amont (pour l'emission ACME). Le
    // port 80 ne sert aucun panneau ; les hotes IP vont encore en 8443.
    table.apply(vec![panel_route(host, Vec::new())]).unwrap();
    let r = get_at(host, "/login");
    assert_eq!(r.status, 503, "{}", r.body_text());
    assert!(!r.body_text().to_lowercase().contains("get /login"));
    let r = get_at("203.0.113.7", "/setup?step=2");
    assert_eq!(r.status, 301);
    assert_eq!(
        r.header("location"),
        Some("https://203.0.113.7:8443/setup?step=2")
    );

    // Route servie mais sans certificat dans ce proxy : jamais transmise en
    // HTTP clair.
    table
        .apply(vec![panel_route(host, vec![harness().upstream])])
        .unwrap();
    let r = get_at(host, "/login");
    assert_eq!(r.status, 503, "{}", r.body_text());
    assert!(!r.body_text().to_lowercase().contains("get /login"));

    // Servi sur son domaine mais pas encore confirme : l'acces direct reste
    // ouvert, les hotes IP et l'hote configure y sont renvoyes, sans jamais
    // nommer le domaine.
    for (h, want) in [
        ("203.0.113.7:80", "https://203.0.113.7:8443/setup?step=2"),
        ("[2001:db8::1]", "https://[2001:db8::1]:8443/setup?step=2"),
        (
            "panel.example.com",
            "https://panel.example.com:8443/setup?step=2",
        ),
    ] {
        let r = get_at(h, "/setup?step=2");
        assert_eq!(r.status, 301, "{h}");
        assert_eq!(r.header("location"), Some(want), "{h}");
        assert!(r.body.is_empty(), "{h}");
    }

    // Confirme : l'hote du panneau configure recoit lui aussi le 404 sobre,
    // sans `Location` ni nom (il peut se deduire de l'IP).
    table
        .apply(vec![confirmed_panel_route(host, vec![harness().upstream])])
        .unwrap();
    let r = get_at("panel.example.com", "/setup?step=2");
    assert_eq!(r.status, 404);
    assert_eq!(r.header("location"), None);
    assert!(!r.body_text().contains("switch"), "{}", r.body_text());

    // Certificat installe : 308 vers HTTPS (defis exclus).
    let ck = rcgen::generate_simple_self_signed(vec![host.to_string()]).unwrap();
    tls.certs
        .install(host, &ck.cert.pem(), &ck.signing_key.serialize_pem())
        .unwrap();
    let r = get_at(host, "/login?x=1");
    assert_eq!(r.status, 308);
    assert_eq!(
        r.header("location"),
        Some("https://panel.switch.example/login?x=1")
    );
}

/// Domaine du panneau confirme : une requete HTTP ou HTTPS vers un hote IP
/// sans route recoit un 404 neutre, sans `Location` et sans le nom du
/// domaine.
#[test]
fn ip_host_after_confirm_no_panel_name() {
    let table = Arc::new(RouteTable::new());
    let tls = TlsAssets::memory();
    let (https, get_at) = panel_server(&table, &tls);
    let host = "panel.hidden.example";
    table
        .apply(vec![confirmed_panel_route(host, vec![harness().upstream])])
        .unwrap();
    let ck = rcgen::generate_simple_self_signed(vec![host.to_string()]).unwrap();
    let cert_pem = ck.cert.pem();
    tls.certs
        .install(host, &cert_pem, &ck.signing_key.serialize_pem())
        .unwrap();

    let leaks = |r: &Response| {
        let all = format!("{:?} {}", r.headers, r.body_text()).to_lowercase();
        all.contains("hidden") || all.contains("8443")
    };
    for h in [
        "203.0.113.7",
        "203.0.113.7:80",
        "[2001:db8::1]",
        "[2001:db8::1]:8080",
    ] {
        let r = get_at(h, "/setup?step=2");
        assert_eq!(r.status, 404, "{h}");
        assert_eq!(r.header("location"), None, "{h}");
        assert!(!leaks(&r), "{h} : {:?} {}", r.headers, r.body_text());
    }
    // HTTPS : SNI du domaine (certificat valide), `Host` IP.
    let reply = tls_request_at(https, host, "203.0.113.7", cert_pem.as_bytes())
        .expect("poignee de main TLS");
    assert!(reply.starts_with("HTTP/1.1 404"), "{reply}");
    let (head, body) = reply.split_once("\r\n\r\n").unwrap_or((&reply, ""));
    assert!(!head.to_lowercase().contains("location"), "{reply}");
    assert!(!body.contains("hidden"), "{reply}");

    // Retire (ou jamais confirme) : de nouveau l'acces direct.
    table
        .apply(vec![panel_route(host, vec![harness().upstream])])
        .unwrap();
    let r = get_at("203.0.113.7", "/");
    assert_eq!(r.status, 301);
    assert_eq!(r.header("location"), Some("https://203.0.113.7:8443/"));
}

/// Erreur rustls d'une poignee de main ratee cote client.
fn rustls_error(e: &std::io::Error) -> Option<&rustls::Error> {
    e.get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
}

/// Poignee de main vers `addr` : `name` sert a verifier le certificat ;
/// `sni` faux : aucun SNI envoye. Renvoie le certificat presente ou
/// l'erreur.
fn handshake_at(
    addr: SocketAddr,
    name: rustls::pki_types::ServerName<'static>,
    sni: bool,
    root: &[u8],
) -> Result<Vec<u8>, std::io::Error> {
    use pingora::tls::{ClientConfig, RootCertStore, TlsConnector};
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        shared::tls::install().unwrap();
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(root).unwrap())
            .unwrap();
        let mut config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.enable_sni = sni;
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let tls = tokio::time::timeout(
            Duration::from_secs(5),
            TlsConnector::from(Arc::new(config)).connect(name, tcp),
        )
        .await
        .expect("reponse rapide")?;
        let presented = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|c| c.first())
            .map(|c| c.as_ref().to_vec())
            .unwrap_or_default();
        Ok(presented)
    })
}

/// Sans SNI, ou avec une adresse IP pour nom (rustls n'envoie alors aucun
/// SNI), le certificat du panneau n'est jamais presente : alerte
/// `unrecognized_name`, et le proxy reste disponible.
#[test]
fn no_sni_handshake_no_panel_cert() {
    use rustls::pki_types::ServerName;
    let table = Arc::new(RouteTable::new());
    let tls = TlsAssets::memory();
    let (https, get_at) = panel_server(&table, &tls);
    let host = "panel.nosni.example";
    table
        .apply(vec![confirmed_panel_route(host, vec![harness().upstream])])
        .unwrap();
    let ck = rcgen::generate_simple_self_signed(vec![host.to_string()]).unwrap();
    let cert_pem = ck.cert.pem();
    tls.certs
        .install(host, &cert_pem, &ck.signing_key.serialize_pem())
        .unwrap();
    let name = || ServerName::try_from(host.to_string()).unwrap();

    // Temoin : avec SNI, le certificat du panneau est presente.
    let presented = handshake_at(https, name(), true, cert_pem.as_bytes()).expect("avec SNI");
    assert_eq!(presented, ck.cert.der().to_vec());

    let unrecognized = rustls::Error::AlertReceived(rustls::AlertDescription::UnrecognisedName);
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    for (what, server_name, sni) in [
        ("sans SNI", name(), false),
        ("IP pour nom", ServerName::IpAddress(ip.into()), true),
    ] {
        let e = handshake_at(https, server_name, sni, cert_pem.as_bytes()).expect_err(what);
        assert_eq!(rustls_error(&e), Some(&unrecognized), "{what} : {e}");
    }
    // Le proxy reste disponible.
    assert_eq!(get_at("unknown.nosni.example", "/").status, 404);
    let presented = handshake_at(https, name(), true, cert_pem.as_bytes()).expect("avec SNI");
    assert!(!presented.is_empty());
}

/// Le SNI de la poignee de main et l'en-tete `Host` doivent designer le
/// meme hote route : sinon 421 (requete mal dirigee), jamais transmise.
#[test]
fn https_host_must_match_the_sni_of_the_handshake() {
    let a = "sni-a.forward.example";
    let b = "sni-b.forward.example";
    add_routes(vec![upstream_route(a), upstream_route(b)]);
    // Un certificat qui couvre les deux noms : seule la verification du
    // proxy peut refuser.
    let ck = rcgen::generate_simple_self_signed(vec![a.to_string(), b.to_string()]).unwrap();
    let cert_pem = ck.cert.pem();
    let key_pem = ck.signing_key.serialize_pem();
    for host in [a, b] {
        harness()
            .tls
            .certs
            .install(host, &cert_pem, &key_pem)
            .unwrap();
    }
    let ok = tls_request(a, a, cert_pem.as_bytes()).unwrap();
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    let ok = tls_request(a, "SNI-A.forward.example.", cert_pem.as_bytes()).unwrap();
    assert!(
        ok.starts_with("HTTP/1.1 200"),
        "casse et point final : {ok}"
    );
    let crossed = tls_request(a, b, cert_pem.as_bytes()).unwrap();
    assert!(crossed.starts_with("HTTP/1.1 421"), "{crossed}");
    assert!(!crossed.contains("x-forwarded-proto"), "jamais transmise");
}

/// Lit jusqu'a la fermeture (ou `wait`) ; renvoie les octets recus et le
/// temps ecoule.
fn read_until_closed(s: &mut TcpStream, wait: Duration) -> (Vec<u8>, Duration) {
    s.set_read_timeout(Some(wait)).unwrap();
    let start = std::time::Instant::now();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    (out, start.elapsed())
}

/// Delai total de lecture des en-tetes : un client qui envoie ses en-tetes
/// octet par octet (chaque lecture sous le delai de Pingora) est coupe a
/// l'echeance, sans reponse ; des en-tetes lus a temps desarment le delai
/// (corps lent accepte).
#[test]
fn slow_headers_are_cut_at_the_total_header_deadline() {
    let limits = ConnLimits {
        header_timeout: Duration::from_secs(1),
        ..ConnLimits::default()
    };
    let (http, _) = start_server(Arc::new(RouteTable::new()), &TlsAssets::memory(), limits);
    let mut s = TcpStream::connect(http).unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: unknown.example.net\r\n")
        .unwrap();
    let start = std::time::Instant::now();
    let mut cut = false;
    for _ in 0..40 {
        thread::sleep(Duration::from_millis(100));
        if s.write_all(b"X").is_err() {
            cut = true;
            break;
        }
    }
    let (out, _) = read_until_closed(&mut s, Duration::from_secs(5));
    let waited = start.elapsed();
    assert!(cut || out.is_empty(), "{:?}", String::from_utf8_lossy(&out));
    assert!(
        !String::from_utf8_lossy(&out).contains("HTTP/1.1 4"),
        "coupee sans reponse : {:?}",
        String::from_utf8_lossy(&out)
    );
    assert!(waited < Duration::from_secs(4), "{waited:?}");

    // En-tetes complets a temps, corps envoye apres l'echeance : servi.
    add_routes(vec![upstream_route("slow-body.forward.example")]);
    let table = harness().table.clone();
    let (http, _) = start_server(table, &TlsAssets::memory(), limits);
    let mut s = TcpStream::connect(http).unwrap();
    s.write_all(
        b"POST / HTTP/1.1\r\nHost: slow-body.forward.example\r\nContent-Length: 5\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    thread::sleep(Duration::from_millis(1500));
    s.write_all(b"hello").unwrap();
    let (out, _) = read_until_closed(&mut s, Duration::from_secs(10));
    let text = String::from_utf8_lossy(&out);
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
}

/// Poignee de main TLS bornee : une connexion qui n'envoie rien (ou un
/// ClientHello incomplet) est fermee au bout du delai de poignee de main,
/// pas apres les 60 s de Pingora.
#[test]
fn tls_handshake_time_is_bounded() {
    let limits = ConnLimits {
        tls_handshake_timeout: Duration::from_secs(1),
        ..ConnLimits::default()
    };
    let (_, https) = start_server(Arc::new(RouteTable::new()), &TlsAssets::memory(), limits);
    let start = std::time::Instant::now();
    let mut silent = TcpStream::connect(https).unwrap();
    let mut partial = TcpStream::connect(https).unwrap();
    // Debut d'un enregistrement TLS handshake annoncant 512 octets.
    partial
        .write_all(&[0x16, 0x03, 0x01, 0x02, 0x00, 0x01])
        .unwrap();
    for s in [&mut silent, &mut partial] {
        read_until_closed(s, Duration::from_secs(10));
        let waited = start.elapsed();
        assert!(
            waited >= Duration::from_millis(700) && waited < Duration::from_secs(4),
            "{waited:?}"
        );
    }
}

/// Une meme IP (un NAT) ne peut tenir qu'un nombre borne de poignees de
/// main en cours : au-dela, refus immediat, sans toucher au port 80 ; la
/// place revient apres le delai de poignee de main.
#[test]
fn pending_tls_handshakes_are_capped_per_ip_and_expire() {
    let limits = ConnLimits {
        max_pending_tls_per_ip: 3,
        tls_handshake_timeout: Duration::from_secs(1),
        first_byte_timeout: Duration::from_secs(30),
        ..ConnLimits::default()
    };
    let (http, https) = start_server(Arc::new(RouteTable::new()), &TlsAssets::memory(), limits);
    let held: Vec<TcpStream> = (0..3).map(|_| TcpStream::connect(https).unwrap()).collect();
    thread::sleep(Duration::from_millis(200));
    let mut extra = TcpStream::connect(https).unwrap();
    let (_, waited) = read_until_closed(&mut extra, Duration::from_secs(5));
    assert!(
        waited < Duration::from_millis(700),
        "refus immediat : {waited:?}"
    );
    assert_eq!(try_status(http), Some(404), "port 80 libre");
    drop(held);
    // Delai de poignee de main (1 s) + marge de l'admission (1 s).
    thread::sleep(Duration::from_millis(2500));
    let mut again = TcpStream::connect(https).unwrap();
    let (_, waited) = read_until_closed(&mut again, Duration::from_secs(5));
    assert!(waited >= Duration::from_millis(700), "admise : {waited:?}");
}

/// Lit une reponse dont le corps a une longueur annoncee
/// (`Content-Length`), sans attendre la fermeture : renvoie le statut.
fn read_one_response(s: &mut TcpStream) -> u16 {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(s.read(&mut byte).unwrap(), 1, "reponse tronquee");
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let len: usize = head
        .split("\r\n")
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.trim().parse().unwrap())
        .expect("Content-Length");
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).unwrap();
    head.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Connexion persistante : l'echeance totale de lecture des en-tetes
/// (20 s) s'applique aussi a la requete suivante, pas seulement a la
/// premiere. Une requete complete est servie, puis les en-tetes de la
/// suivante arrivent octet par octet (chaque octet bien sous le delai de
/// lecture de Pingora) : la connexion est coupee vers 20 s, sans reponse.
#[test]
fn keepalive_second_request_headers_deadline() {
    add_routes(vec![upstream_route("keepalive.forward.example")]);
    let mut s = TcpStream::connect(harness().http).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: keepalive.forward.example\r\n\r\n")
        .unwrap();
    assert_eq!(read_one_response(&mut s), 200);
    let start = std::time::Instant::now();
    s.write_all(b"GET / HTTP/1.1\r\nHost: keepalive.forward.example\r\n")
        .unwrap();
    // Un octet toutes les 500 ms ; la lecture (bornee a 500 ms) sert aussi
    // d'attente et voit la fermeture.
    s.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    let waited = loop {
        match s.read(&mut buf) {
            Ok(0) => break start.elapsed(),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break start.elapsed(),
        }
        assert!(
            start.elapsed() < Duration::from_secs(40),
            "connexion jamais coupee"
        );
        if s.write_all(b"X").is_err() {
            break start.elapsed();
        }
    };
    assert!(
        out.is_empty(),
        "coupee sans reponse : {:?}",
        String::from_utf8_lossy(&out)
    );
    assert!(
        waited >= Duration::from_secs(19) && waited <= Duration::from_secs(22),
        "{waited:?}"
    );
}

/// Plafond par IP par defaut : 64 connexions simultanees.
#[test]
fn per_ip_cap_64() {
    let limits = ConnLimits {
        first_byte_timeout: Duration::from_secs(30),
        ..ConnLimits::default()
    };
    assert_eq!(limits.max_connections_per_ip, 64);
    let (http, _) = start_server(Arc::new(RouteTable::new()), &TlsAssets::memory(), limits);
    // La sonde de demarrage de start_server est deja liberee.
    for _ in 0..50 {
        if try_status(http) == Some(404) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let mut held: Vec<TcpStream> = (0..63).map(|_| TcpStream::connect(http).unwrap()).collect();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(try_status(http), Some(404), "64e connexion admise");
    thread::sleep(Duration::from_millis(200));
    held.push(TcpStream::connect(http).unwrap());
    thread::sleep(Duration::from_millis(200));
    assert_eq!(try_status(http), None, "65e connexion refusee");
    drop(held);
}

/// Amont qui renvoie un gros corps (64 Mio) sans jamais s'arreter avant.
fn start_big_upstream() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match conn.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                let total = 64 * 1024 * 1024;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                );
                if conn.write_all(reply.as_bytes()).is_err() {
                    return;
                }
                let chunk = vec![b'x'; 64 * 1024];
                for _ in 0..(total / chunk.len()) {
                    if conn.write_all(&chunk).is_err() {
                        return;
                    }
                }
            });
        }
    });
    addr
}

/// Amont qui lit tout le corps annonce avant de repondre `got it`.
fn start_body_upstream() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match conn.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                let text = String::from_utf8_lossy(&head).to_lowercase();
                let len: usize = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; len];
                if conn.read_exact(&mut body).is_err() {
                    return;
                }
                let _ = conn.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ngot it",
                );
            });
        }
    });
    addr
}

/// Serveur de test dont une route `host` pointe vers `upstream`.
fn server_for(host: &str, upstream: SocketAddr, io: IoTimeouts) -> SocketAddr {
    let table = Arc::new(RouteTable::with_loopback_upstreams());
    table
        .apply(vec![Route {
            upstreams: vec![upstream],
            ..upstream_route(host)
        }])
        .unwrap();
    start_server_with(table, &TlsAssets::memory(), ConnLimits::default(), io).0
}

/// Un client qui ne lit pas la reponse : le proxy coupe apres le delai
/// d'ecriture au lieu de garder la connexion indefiniment.
#[test]
fn client_not_reading_response_cut_after_write_timeout() {
    let io = IoTimeouts {
        write: Duration::from_secs(1),
        ..IoTimeouts::default()
    };
    let http = server_for("big.forward.example", start_big_upstream(), io);
    let mut s = TcpStream::connect(http).unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: big.forward.example\r\nConnection: close\r\n\r\n")
        .unwrap();
    // Aucune lecture : les tampons se remplissent, puis le delai coupe.
    thread::sleep(Duration::from_secs(5));
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut got = 0usize;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    assert!(
        got < 48 * 1024 * 1024,
        "connexion coupee avant la fin du corps, {got} octets recus"
    );
}

/// Un corps de requete qui goutte reste borne par la duree totale.
#[test]
fn slow_body_cut_after_total_deadline() {
    let io = IoTimeouts {
        request_body_total: Duration::from_secs(2),
        min_body_rate: 0,
        ..IoTimeouts::default()
    };
    let http = server_for("drip.forward.example", start_body_upstream(), io);
    let mut s = TcpStream::connect(http).unwrap();
    s.write_all(
        b"POST / HTTP/1.1\r\nHost: drip.forward.example\r\nContent-Length: 100\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    let start = std::time::Instant::now();
    for _ in 0..40 {
        if s.write_all(b"x").is_err() {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    let (out, _) = read_until_closed(&mut s, Duration::from_secs(5));
    let text = String::from_utf8_lossy(&out);
    assert!(
        start.elapsed() < Duration::from_secs(8),
        "{:?}",
        start.elapsed()
    );
    assert!(!text.starts_with("HTTP/1.1 200"), "{text}");
}

/// Un corps sous 1 Kio/s est coupe une fois le delai de grace passe : le
/// proxy ferme bien avant la fin de l'envoi du client, et l'amont ne recoit
/// jamais le corps entier (la duree totale reste a 300 s pour isoler le
/// debit).
#[test]
fn slow_body_below_minimum_rate_is_cut() {
    let io = IoTimeouts {
        min_body_rate: 1024,
        body_rate_grace: Duration::from_secs(1),
        ..IoTimeouts::default()
    };
    let http = server_for("rate.forward.example", start_body_upstream(), io);
    let mut s = TcpStream::connect(http).unwrap();
    s.write_all(
        b"POST / HTTP/1.1\r\nHost: rate.forward.example\r\nContent-Length: 100\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    let start = std::time::Instant::now();
    // Sans coupure, les 100 octets arrivent en 25 s (un octet toutes les
    // 250 ms) et l'amont repond 200.
    let mut sent_all = true;
    for _ in 0..100 {
        if s.write_all(b"x").is_err() {
            sent_all = false;
            break;
        }
        thread::sleep(Duration::from_millis(250));
        let mut probe = [0u8; 1];
        s.set_nonblocking(true).unwrap();
        let closed = matches!(s.read(&mut probe), Ok(0) | Ok(1));
        s.set_nonblocking(false).unwrap();
        if closed {
            // Reponse ou fermeture recue avant la fin de l'envoi.
            sent_all = false;
            break;
        }
    }
    let (out, _) = read_until_closed(&mut s, Duration::from_secs(5));
    let text = String::from_utf8_lossy(&out);
    assert!(!sent_all, "le proxy a laisse passer tout le corps lent");
    assert!(
        start.elapsed() < Duration::from_secs(12),
        "{:?}",
        start.elapsed()
    );
    assert!(!text.starts_with("HTTP/1.1 200"), "{text}");
}

/// Amont WebSocket : repond 101 puis renvoie en echo tout ce qu'il recoit.
fn start_ws_upstream() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match conn.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                if conn
                    .write_all(
                        b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
                    )
                    .is_err()
                {
                    return;
                }
                let mut buf = [0u8; 256];
                while let Ok(n) = conn.read(&mut buf) {
                    if n == 0 || conn.write_all(&buf[..n]).is_err() {
                        return;
                    }
                }
            });
        }
    });
    addr
}

/// Une connexion mise a niveau (WebSocket) n'est soumise ni a la duree
/// totale du corps, ni au debit minimal, ni au delai de lecture : elle
/// echange encore des messages bien apres ces echeances.
#[test]
fn upgraded_connection_is_not_cut_by_body_deadlines() {
    let io = IoTimeouts {
        read: Duration::from_secs(2),
        request_body_total: Duration::from_secs(2),
        min_body_rate: 1024,
        body_rate_grace: Duration::from_secs(1),
        ..IoTimeouts::default()
    };
    let http = server_for("wsrate.forward.example", start_ws_upstream(), io);
    let mut s = TcpStream::connect(http).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(
        b"GET /ws HTTP/1.1\r\nHost: wsrate.forward.example\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
    )
    .unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(s.read(&mut byte).unwrap(), 1, "{head:?}");
        head.push(byte[0]);
    }
    assert!(
        String::from_utf8_lossy(&head).starts_with("HTTP/1.1 101"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    // Messages espaces de 3,5 s : au-dela de la grace (1 s), de la duree
    // totale (2 s) et du delai de lecture (2 s), a moins de 1 Kio/s.
    for round in 0..3u8 {
        thread::sleep(Duration::from_millis(3500));
        s.write_all(&[b'a' + round]).unwrap();
        let mut echo = [0u8; 1];
        s.read_exact(&mut echo).unwrap();
        assert_eq!(echo[0], b'a' + round);
    }
}

#[test]
fn identity_headers_stripped() {
    add_routes(vec![upstream_route("ident.forward.example")]);
    let names = [
        "X-Forwarded-For",
        "Forwarded",
        "X-Real-IP",
        "X-Forwarded-Proto",
        "X-Forwarded-Host",
        "X-Forwarded-Port",
        "X-Client-IP",
        "True-Client-IP",
        "CF-Connecting-IP",
        "Fastly-Client-IP",
        "X-Cluster-Client-IP",
    ];
    let mut extra = String::new();
    for n in names {
        extra.push_str(&format!("{n}: 198.51.100.9\r\n"));
        extra.push_str(&format!("{}: 198.51.100.8\r\n", n.replace('-', "_")));
    }
    extra.push_str("X-Kept: yes\r\n");
    let r = get("ident.forward.example", "/", &extra);
    assert_eq!(r.status, 200, "{}", r.body_text());
    let seen = r.body_text().to_lowercase();
    assert!(!seen.contains("198.51.100."), "{seen}");
    assert!(seen.contains("x-kept: yes\r\n"), "{seen}");
    assert!(seen.contains("x-forwarded-for: 127.0.0.1\r\n"), "{seen}");
    assert_eq!(seen.matches("x-forwarded-for").count(), 1, "{seen}");
}

#[test]
fn upstream_host_normalized() {
    add_routes(vec![upstream_route("hostnorm.forward.example")]);
    let port = harness().http.port();
    // Majuscules, point final et port quelconque : minuscules, sans point,
    // port remplace par celui de l'ecoute (non standard ici).
    let r = get("HostNorm.Forward.Example.:9", "/", "");
    assert_eq!(r.status, 200, "{}", r.body_text());
    let seen = r.body_text().to_lowercase();
    assert!(
        seen.contains(&format!("host: hostnorm.forward.example:{port}\r\n")),
        "{seen}"
    );
    assert_eq!(seen.matches("host:").count(), 1, "{seen}");
    // Sans port : aucun port ajoute.
    let r = get("HostNorm.Forward.Example.", "/", "");
    let seen = r.body_text().to_lowercase();
    assert!(
        seen.contains("host: hostnorm.forward.example\r\n"),
        "{seen}"
    );
}

/// ClientHello brut (message de poignee de main, sans en-tete
/// d'enregistrement) : TLS 1.3 ou 1.2, groupe x25519, liste de partages de
/// cle vide (un serveur TLS 1.3 repond alors par un HelloRetryRequest) ;
/// `sni` : valeur brute de l'extension `server_name`, s'il y en a une.
fn raw_client_hello(sni: Option<&[u8]>) -> Vec<u8> {
    fn ext(out: &mut Vec<u8>, kind: u16, data: &[u8]) {
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&(data.len() as u16).to_be_bytes());
        out.extend_from_slice(data);
    }
    let mut exts = Vec::new();
    if let Some(name) = sni {
        let mut entry = vec![0];
        entry.extend_from_slice(&(name.len() as u16).to_be_bytes());
        entry.extend_from_slice(name);
        let mut data = (entry.len() as u16).to_be_bytes().to_vec();
        data.extend_from_slice(&entry);
        ext(&mut exts, 0, &data);
    }
    ext(&mut exts, 10, &[0, 2, 0x00, 0x1d]); // supported_groups : x25519
    ext(&mut exts, 11, &[1, 0]); // ec_point_formats : non compresse
    ext(&mut exts, 13, &[0, 4, 0x04, 0x03, 0x08, 0x04]); // signature_algorithms
    ext(&mut exts, 43, &[4, 0x03, 0x04, 0x03, 0x03]); // supported_versions
    ext(&mut exts, 51, &[0, 0]); // key_share : liste vide
    let mut body = vec![0x03, 0x03];
    body.extend_from_slice(&[0x42; 32]); // aleas
    body.push(0); // identifiant de session vide
    body.extend_from_slice(&[0, 6, 0x13, 0x01, 0xc0, 0x2b, 0xc0, 0x2f]); // suites
    body.extend_from_slice(&[1, 0]); // compression nulle
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);
    let mut msg = vec![1];
    let n = body.len();
    msg.extend_from_slice(&[(n >> 16) as u8, (n >> 8) as u8, n as u8]);
    msg.extend_from_slice(&body);
    msg
}

/// Enregistrement TLS de poignee de main contenant `fragment`.
fn handshake_record(fragment: &[u8]) -> Vec<u8> {
    let mut rec = vec![0x16, 0x03, 0x01];
    rec.extend_from_slice(&(fragment.len() as u16).to_be_bytes());
    rec.extend_from_slice(fragment);
    rec
}

/// Envoie `raw` au port HTTPS et lit la reponse (jusqu'a la fermeture ou
/// 3 s sans donnees : la connexion refusee peut rester ouverte jusqu'a
/// l'echeance de la poignee de main).
fn raw_tls_exchange(addr: SocketAddr, raw: &[u8]) -> Vec<u8> {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.write_all(raw).unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    out
}

/// Types des enregistrements TLS recus (s'arrete a un enregistrement
/// incomplet).
fn record_types(mut bytes: &[u8]) -> Vec<u8> {
    let mut types = Vec::new();
    while bytes.len() >= 5 {
        types.push(bytes[0]);
        let len = usize::from(u16::from_be_bytes([bytes[3], bytes[4]]));
        bytes = &bytes[(5 + len).min(bytes.len())..];
    }
    types
}

/// ClientHello ecrits a la main : une adresse IP litterale en SNI, ou un
/// ClientHello coupe en deux enregistrements (sans nom, ou avec une IP),
/// ne recoivent jamais d'enregistrement de poignee de main (ni ServerHello
/// ni Certificate), seulement une alerte ou rien.
#[test]
fn raw_client_hello_with_ip_sni_or_fragmented_gets_no_certificate() {
    let table = Arc::new(RouteTable::new());
    let tls = TlsAssets::memory();
    let (https, get_at) = panel_server(&table, &tls);
    let host = "panel.rawhello.example";
    table
        .apply(vec![confirmed_panel_route(host, vec![harness().upstream])])
        .unwrap();
    let ck = rcgen::generate_simple_self_signed(vec![host.to_string()]).unwrap();
    tls.certs
        .install(host, &ck.cert.pem(), &ck.signing_key.serialize_pem())
        .unwrap();
    let cert_der = ck.cert.der().to_vec();
    let no_cert = |what: &str, out: &[u8]| {
        let types = record_types(out);
        assert!(
            types.iter().all(|t| *t == 0x15),
            "{what} : enregistrements recus {types:?}"
        );
        assert!(
            !out.windows(cert_der.len().min(64))
                .any(|w| w == &cert_der[..cert_der.len().min(64)]),
            "{what} : certificat present"
        );
    };

    // Temoin : le meme ClientHello avec le nom du panneau recoit bien une
    // poignee de main (le message est donc lisible par rustls).
    let ok = raw_tls_exchange(
        https,
        &handshake_record(&raw_client_hello(Some(host.as_bytes()))),
    );
    assert_eq!(record_types(&ok).first(), Some(&0x16), "temoin : {ok:?}");

    // Adresse IP litterale en SNI, en un seul enregistrement : alerte
    // `unrecognized_name` envoyee par le proxy avant rustls.
    for ip in [&b"203.0.113.7"[..], &b"127.0.0.1"[..], &b"2001:db8::1"[..]] {
        let what = String::from_utf8_lossy(ip).into_owned();
        let out = raw_tls_exchange(https, &handshake_record(&raw_client_hello(Some(ip))));
        assert!(
            out.starts_with(&ciphera_proxy::client_hello::UNRECOGNIZED_NAME_ALERT),
            "{what} : {out:?}"
        );
        no_cert(&what, &out);
    }

    // ClientHello coupe en deux enregistrements : le proxy le laisse a
    // rustls, dont le choix du certificat refuse aussi (aucun nom DNS). La
    // reponse est soit vide (fermeture sans alerte), soit une seule alerte :
    // jamais d'enregistrement de poignee de main.
    for (what, sni) in [
        ("fragmente sans SNI", None),
        ("fragmente, IP en SNI", Some(&b"203.0.113.7"[..])),
    ] {
        let hello = raw_client_hello(sni);
        let (a, b) = hello.split_at(20);
        let mut raw = handshake_record(a);
        raw.extend_from_slice(&handshake_record(b));
        let out = raw_tls_exchange(https, &raw);
        let types = record_types(&out);
        assert!(
            out.is_empty() || types == [0x15],
            "{what} : enregistrements recus {types:?}"
        );
        no_cert(what, &out);
    }

    // Le proxy reste disponible.
    assert_eq!(get_at("unknown.rawhello.example", "/").status, 404);
}
