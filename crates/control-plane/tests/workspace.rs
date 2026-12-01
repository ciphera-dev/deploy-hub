//! Espace (`/api/workspace`, `/api/workspace/avatar`) : lecture par tout
//! membre, modification par l'administrateur ou le proprietaire, validation
//! stricte (nom, couleurs, prereglages), avatar lu dans les octets et
//! re-encode, en-tetes de reponse, CSRF, limite de debit, audit.

mod common;

use std::io::Cursor;

use common::api::{Reply, Req, call};
use control_plane::auth::password;
use control_plane::state::AppState;
use image::{ImageEncoder, ImageFormat};
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "correct horse battery staple";
/// Marqueur ecrit dans le segment EXIF de l'image de test.
const EXIF_MARKER: &[u8] = b"GPS-46.2044-6.1432-SECRET";

type Session = (String, String);

async fn instance(state: &AppState) {
    sqlx::query(
        "INSERT INTO instance (id, name, slug, timezone, language) \
         VALUES ($1, 'Acme', 'acme', 'Europe/Zurich', 'fr')",
    )
    .bind(Uuid::new_v4())
    .execute(&state.db)
    .await
    .unwrap();
}

async fn login(state: &AppState, role: &str) -> Session {
    let id = Uuid::new_v4();
    let email = format!("{role}-{}@example.com", id.simple());
    sqlx::query(
        "INSERT INTO users (id, email, password_hash, role, name, email_verified_at) VALUES ($1, $2, $3, $4, 'Test', now())",
    )
    .bind(id)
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
    (r.token(), r.csrf())
}

async fn send(
    state: &AppState,
    s: &Session,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Reply {
    call(
        state,
        method,
        path,
        Req {
            cookie: Some(&s.0),
            csrf: Some(&s.1),
            body,
            ..Req::default()
        },
    )
    .await
}

async fn upload(state: &AppState, s: &Session, content_type: &str, data: Vec<u8>) -> Reply {
    call(
        state,
        "PUT",
        "/api/workspace/avatar",
        Req {
            cookie: Some(&s.0),
            csrf: Some(&s.1),
            bytes: Some((content_type, data)),
            ..Req::default()
        },
    )
    .await
}

fn header<'a>(r: &'a Reply, name: &str) -> &'a str {
    r.headers
        .get(name)
        .unwrap_or_else(|| panic!("en-tete {name}"))
        .to_str()
        .unwrap()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    image::RgbaImage::from_pixel(width, height, image::Rgba([40, 90, 200, 255]))
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    out
}

fn webp(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(width, height, image::Rgba([200, 90, 40, 255]));
    image::codecs::webp::WebPEncoder::new_lossless(&mut out)
        .write_image(img.as_raw(), width, height, image::ExtendedColorType::Rgba8)
        .unwrap();
    out
}

/// JPEG portant un segment APP1 EXIF suivi d'un marqueur reconnaissable.
fn jpeg_with_exif() -> Vec<u8> {
    let mut jpeg = Vec::new();
    let img = image::RgbImage::from_fn(300, 200, |x, y| image::Rgb([x as u8, y as u8, 128]));
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
        .write_image(img.as_raw(), 300, 200, image::ExtendedColorType::Rgb8)
        .unwrap();
    let mut payload = b"Exif\0\0MM\0*\0\0\0\x08\0\0\0\0\0\0".to_vec();
    payload.extend_from_slice(EXIF_MARKER);
    let len = u16::try_from(payload.len() + 2).unwrap().to_be_bytes();
    let mut out = jpeg[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1, len[0], len[1]]);
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

async fn audit_actions(state: &AppState) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM audit_events ORDER BY at, action")
        .fetch_all(&state.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn every_member_reads_only_owner_and_admin_write() {
    let (state, _pg) = common::state().await;
    instance(&state).await;
    for role in ["viewer", "developer", "ops"] {
        let s = login(&state, role).await;
        let r = send(&state, &s, "GET", "/api/workspace", None).await;
        assert_eq!(r.status, 200, "{role} {}", r.raw);
        let ws = r.json();
        assert_eq!(ws["name"], "Acme");
        assert_eq!(ws["slug"], "acme");
        assert_eq!(ws["can_edit"], false, "{role}");
        assert_eq!(ws["theme"], json!({ "preset": "default" }));
        assert_eq!(ws["avatar_color"], 0);
        assert_eq!(ws["avatar_url"], Value::Null);
        assert_eq!(r.cache_control.as_deref(), Some("no-store"));
        for (method, body) in [
            ("PATCH", Some(json!({ "name": "Pirate" }))),
            ("DELETE", None),
        ] {
            let path = if method == "PATCH" {
                "/api/workspace"
            } else {
                "/api/workspace/avatar"
            };
            let r = send(&state, &s, method, path, body).await;
            assert_eq!(r.status, 403, "{role} {method} {}", r.raw);
            assert_eq!(r.code(), "forbidden");
        }
        let r = upload(&state, &s, "image/png", png(8, 8)).await;
        assert_eq!(r.status, 403, "{role} PUT {}", r.raw);
    }
    // Comptes de l'organisation : trois jusqu'ici, puis un de plus a chaque tour.
    for (n, role) in ["admin", "owner"].into_iter().enumerate() {
        let s = login(&state, role).await;
        let r = send(&state, &s, "GET", "/api/workspace", None).await;
        assert_eq!(r.json()["can_edit"], true, "{role}");
        assert_eq!(r.json()["members"], json!(4 + n as i64));
        let r = send(
            &state,
            &s,
            "PATCH",
            "/api/workspace",
            Some(json!({ "name": format!("  Acme {role}  "), "avatar_color": 2 })),
        )
        .await;
        assert_eq!(r.status, 200, "{role} {}", r.raw);
        assert_eq!(r.json()["name"], format!("Acme {role}"), "espaces retires");
        assert_eq!(r.json()["avatar_color"], 2);
    }
    let name: String = sqlx::query_scalar("SELECT name FROM instance")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(name, "Acme owner");
    assert!(
        audit_actions(&state)
            .await
            .contains(&"workspace.update".to_string())
    );
}

#[tokio::test]
async fn theme_and_name_are_validated_strictly() {
    let (state, _pg) = common::state().await;
    instance(&state).await;
    let owner = login(&state, "owner").await;
    let refused = [
        json!({ "name": "" }),
        json!({ "name": "   " }),
        json!({ "name": "x".repeat(101) }),
        json!({ "name": "Acme\u{0007}" }),
        json!({ "name": "Acme\nSAS" }),
        json!({ "avatar_color": 4 }),
        json!({ "avatar_color": -1 }),
        json!({ "avatar_color": 300 }),
        json!({ "theme": { "preset": "neon" } }),
        json!({ "theme": { "preset": "Ocean" } }),
        json!({ "theme": { "preset": "custom" } }),
        json!({ "theme": { "preset": "custom", "colors": ["#7c4dff"] } }),
        json!({ "theme": { "preset": "custom", "colors": ["#7c4dff", "#f97316", "#000000"] } }),
        json!({ "theme": { "preset": "custom", "colors": ["#7C4DFF", "#f97316"] } }),
        json!({ "theme": { "preset": "custom", "colors": ["#7c4dff", "red"] } }),
        json!({ "theme": { "preset": "custom", "colors": ["#7c4dff", "#fff"] } }),
        json!({ "theme": { "preset": "custom", "colors": ["#7c4dff", "#f97316;}"] } }),
        json!({ "theme": { "preset": "custom", "colors": ["#7c4dff", "url(x)"] } }),
        json!({ "theme": { "preset": "ocean", "colors": ["#7c4dff", "#f97316"] } }),
        json!({ "theme": { "preset": "ocean", "css": "body{}" } }),
        json!({ "slug": "autre" }),
        json!({ "avatar_url": "https://example.com/logo.png" }),
        json!({ "name": "Acme", "role": "owner" }),
    ];
    for body in refused {
        let r = send(
            &state,
            &owner,
            "PATCH",
            "/api/workspace",
            Some(body.clone()),
        )
        .await;
        assert_eq!(r.status, 422, "{body} : {}", r.raw);
        assert_eq!(r.code(), "validation_failed", "{body}");
    }
    // Rien n'a change.
    let r = send(&state, &owner, "GET", "/api/workspace", None).await;
    assert_eq!(r.json()["name"], "Acme");
    assert_eq!(r.json()["theme"], json!({ "preset": "default" }));

    // 100 caracteres (multi-octets compris) : accepte, rendu tel quel.
    let long = "é".repeat(100);
    let r = send(
        &state,
        &owner,
        "PATCH",
        "/api/workspace",
        Some(json!({ "name": long })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let html = "<img src=x onerror=alert(1)>";
    let r = send(
        &state,
        &owner,
        "PATCH",
        "/api/workspace",
        Some(json!({ "name": html })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(
        r.json()["name"],
        html,
        "texte stocke tel quel, rendu comme texte"
    );

    for preset in ["ocean", "aurore", "braise", "foret", "mono", "default"] {
        let r = send(
            &state,
            &owner,
            "PATCH",
            "/api/workspace",
            Some(json!({ "theme": { "preset": preset } })),
        )
        .await;
        assert_eq!(r.status, 200, "{preset} {}", r.raw);
        assert_eq!(r.json()["theme"], json!({ "preset": preset }));
    }
    let custom = json!({ "preset": "custom", "colors": ["#7c4dff", "#f97316"] });
    let r = send(
        &state,
        &owner,
        "PATCH",
        "/api/workspace",
        Some(json!({ "theme": custom })),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(r.json()["theme"], custom);
    // Le nom seul ne touche pas au theme.
    let r = send(
        &state,
        &owner,
        "PATCH",
        "/api/workspace",
        Some(json!({ "name": "Nord" })),
    )
    .await;
    assert_eq!(r.json()["theme"], custom);
    // Retour a un prereglage : couleurs effacees.
    let r = send(
        &state,
        &owner,
        "PATCH",
        "/api/workspace",
        Some(json!({ "theme": { "preset": "foret" } })),
    )
    .await;
    assert_eq!(r.json()["theme"], json!({ "preset": "foret" }));
    let colors: Option<Vec<String>> = sqlx::query_scalar("SELECT theme_colors FROM instance")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(colors, None);

    // Seconde barriere : la table refuse aussi une valeur hors regles.
    for sql in [
        "UPDATE instance SET theme_preset = 'neon'",
        "UPDATE instance SET theme_preset = 'custom', theme_colors = ARRAY['#7C4DFF','#000000']",
        "UPDATE instance SET theme_preset = 'custom', theme_colors = NULL",
        "UPDATE instance SET theme_preset = 'ocean', theme_colors = ARRAY['#000000','#000000']",
        "UPDATE instance SET avatar_color = 4",
    ] {
        assert!(
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&state.db)
                .await
                .is_err(),
            "{sql}"
        );
    }
}

#[tokio::test]
async fn writes_need_the_csrf_token() {
    let (state, _pg) = common::state().await;
    instance(&state).await;
    let owner = login(&state, "owner").await;
    for (method, path) in [
        ("PATCH", "/api/workspace"),
        ("PUT", "/api/workspace/avatar"),
        ("DELETE", "/api/workspace/avatar"),
    ] {
        let r = call(
            &state,
            method,
            path,
            Req {
                cookie: Some(&owner.0),
                bytes: (method == "PUT").then(|| ("image/png", png(8, 8))),
                body: (method == "PATCH").then(|| json!({ "name": "Pirate" })),
                ..Req::default()
            },
        )
        .await;
        assert_eq!(r.status, 403, "{method} {path} {}", r.raw);
        assert!(
            r.code().as_str().is_some_and(|c| c.starts_with("csrf")),
            "{method} {path} {}",
            r.raw
        );
    }
    let r = send(&state, &owner, "GET", "/api/workspace", None).await;
    assert_eq!(r.json()["name"], "Acme");
    assert_eq!(r.json()["avatar_url"], Value::Null);
}

#[tokio::test]
async fn avatar_type_comes_from_the_bytes_and_bounds_hold() {
    let (state, _pg) = common::state().await;
    instance(&state).await;
    let admin = login(&state, "admin").await;

    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    for (ct, data) in [
        ("image/png", svg.to_vec()),
        ("image/svg+xml", svg.to_vec()),
        ("image/gif", b"GIF89a\x01\0\x01\0\0\0\0;".to_vec()),
        // Polyglotte GIF/JavaScript.
        ("image/png", b"GIF89a/*<script>alert(1)</script>*/".to_vec()),
        (
            "image/png",
            b"<!doctype html><script>alert(1)</script>".to_vec(),
        ),
        ("image/png", Vec::new()),
    ] {
        let r = upload(&state, &admin, ct, data).await;
        assert_eq!(r.status, 415, "{ct} {}", r.raw);
    }
    // Faux en-tete : signature PNG, contenu illisible.
    let mut broken = png(4, 4);
    broken.truncate(40);
    let r = upload(&state, &admin, "image/png", broken).await;
    assert_eq!(r.status, 422, "{}", r.raw);
    // Plus de 512 Kio : refuse avant tout decodage.
    let mut big = png(4, 4);
    big.resize(512 * 1024 + 1, 0);
    let r = upload(&state, &admin, "image/png", big).await;
    assert_eq!(r.status, 413, "{}", r.raw);
    // Plus de 1024 x 1024 (accepte pour un avatar de compte).
    let r = upload(&state, &admin, "image/png", png(1025, 4)).await;
    assert_eq!(r.status, 422, "{}", r.raw);

    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM instance_avatar")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(n, 0, "rien d'enregistre");
}

#[tokio::test]
async fn avatar_is_reencoded_and_served_safely() {
    let (state, _pg) = common::state().await;
    instance(&state).await;
    let owner = login(&state, "owner").await;
    let viewer = login(&state, "viewer").await;

    let original = jpeg_with_exif();
    assert!(contains(&original, EXIF_MARKER));
    // Content-Type trompeur : seul le contenu compte.
    let r = upload(&state, &owner, "application/octet-stream", original).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    let url = r.json()["avatar_url"].as_str().unwrap().to_string();
    assert!(url.starts_with("/api/workspace/avatar?v="), "{url}");

    // Tout membre voit l'URL et lit l'image.
    let r = send(&state, &viewer, "GET", "/api/workspace", None).await;
    assert_eq!(r.json()["avatar_url"], json!(url));
    let r = send(&state, &viewer, "GET", &url, None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(header(&r, "content-type"), "image/png");
    assert_eq!(header(&r, "x-content-type-options"), "nosniff");
    assert_eq!(header(&r, "content-disposition"), "inline");
    assert_eq!(
        header(&r, "cache-control"),
        "private, max-age=31536000, immutable"
    );
    let tag = header(&r, "etag").to_string();
    assert!(tag.starts_with("\"ws-"), "{tag}");
    assert!(!contains(&r.bytes, EXIF_MARKER), "EXIF retire");
    assert!(!contains(&r.bytes, b"Exif"));
    assert_eq!(image::guess_format(&r.bytes).unwrap(), ImageFormat::Png);
    let img = image::load_from_memory(&r.bytes).unwrap();
    assert_eq!((img.width(), img.height()), (256, 256));

    // Sans version : revalidation ; ETag connu : 304 sans corps.
    let r = send(&state, &viewer, "GET", "/api/workspace/avatar", None).await;
    assert_eq!(header(&r, "cache-control"), "private, no-cache");
    let r = call(
        &state,
        "GET",
        "/api/workspace/avatar",
        Req {
            cookie: Some(&viewer.0),
            headers: vec![("if-none-match", tag.clone())],
            ..Req::default()
        },
    )
    .await;
    assert_eq!(r.status, 304, "{}", r.raw);
    assert!(r.bytes.is_empty());
    assert_eq!(header(&r, "content-type"), "image/png");

    // Sans session : rien.
    let r = call(&state, "GET", "/api/workspace/avatar", Req::default()).await;
    assert_eq!(r.status, 401, "{}", r.raw);

    // PNG et WebP acceptes ; une seule image gardee.
    for (ct, data) in [("image/png", png(300, 100)), ("image/webp", webp(64, 64))] {
        let r = upload(&state, &owner, ct, data).await;
        assert_eq!(r.status, 200, "{ct} {}", r.raw);
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM instance_avatar")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(n, 1);

    // L'avatar du compte et celui de l'espace sont distincts.
    let r = send(&state, &owner, "GET", "/api/me/avatar", None).await;
    assert_eq!(r.status, 404, "{}", r.raw);

    let r = send(&state, &owner, "DELETE", "/api/workspace/avatar", None).await;
    assert_eq!(r.status, 204, "{}", r.raw);
    let r = send(&state, &viewer, "GET", "/api/workspace/avatar", None).await;
    assert_eq!(r.status, 404, "{}", r.raw);
    let r = send(&state, &viewer, "GET", "/api/workspace", None).await;
    assert_eq!(r.json()["avatar_url"], Value::Null);

    let actions = audit_actions(&state).await;
    assert!(actions.contains(&"workspace.avatar.updated".to_string()));
    assert!(actions.contains(&"workspace.avatar.deleted".to_string()));
}

#[tokio::test]
async fn avatar_uploads_are_rate_limited() {
    let (state, _pg) = common::state().await;
    instance(&state).await;
    let owner = login(&state, "owner").await;
    for i in 0..5 {
        let r = upload(&state, &owner, "image/png", png(8, 8)).await;
        assert_eq!(r.status, 200, "envoi {i} {}", r.raw);
    }
    let r = upload(&state, &owner, "image/png", png(8, 8)).await;
    assert_eq!(r.status, 429, "{}", r.raw);
    assert!(r.retry_after.is_some());
    // Un autre compte n'est pas touche.
    let admin = login(&state, "admin").await;
    let r = upload(&state, &admin, "image/png", png(8, 8)).await;
    assert_eq!(r.status, 200, "{}", r.raw);
}

#[tokio::test]
async fn unconfigured_instance_answers_404() {
    let (state, _pg) = common::state().await;
    let owner = login(&state, "owner").await;
    let r = send(&state, &owner, "GET", "/api/workspace", None).await;
    assert_eq!(r.status, 404, "{}", r.raw);
    let r = send(
        &state,
        &owner,
        "PATCH",
        "/api/workspace",
        Some(json!({ "name": "X" })),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.raw);
    let r = upload(&state, &owner, "image/png", png(8, 8)).await;
    assert_eq!(r.status, 404, "{}", r.raw);
}
