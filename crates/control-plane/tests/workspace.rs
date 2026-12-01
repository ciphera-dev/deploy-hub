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
        // `id` et `slug` : reserves a qui peut modifier ; le nombre de
        // membres reste visible de tous.
        assert!(ws.get("id").is_none(), "{role} {ws}");
        assert!(ws.get("slug").is_none(), "{role} {ws}");
        assert!(ws["members"].is_i64(), "{role} {ws}");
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
        let r = upload(&state, &s, "image/png", png(32, 32)).await;
        assert_eq!(r.status, 403, "{role} PUT {}", r.raw);
    }
    // Comptes de l'organisation : trois jusqu'ici, puis un de plus a chaque tour.
    for (n, role) in ["admin", "owner"].into_iter().enumerate() {
        let s = login(&state, role).await;
        let r = send(&state, &s, "GET", "/api/workspace", None).await;
        assert_eq!(r.json()["can_edit"], true, "{role}");
        assert_eq!(r.json()["slug"], "acme", "{role}");
        assert!(r.json()["id"].is_string(), "{role}");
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
        // Caracteres invisibles ou de direction (usurpation visuelle).
        json!({ "name": "Acme\u{202E}nimda" }),
        json!({ "name": "Ac\u{200B}me" }),
        json!({ "name": "\u{2066}Acme\u{2069}" }),
        json!({ "name": "\u{FEFF}Acme" }),
        json!({ "name": "Acme\u{2028}SAS" }),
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
        // Elements NULL, deux dimensions, indice qui ne commence pas a 1 :
        // un CHECK dont le resultat est NULL passerait.
        "UPDATE instance SET theme_preset = 'custom', theme_colors = ARRAY[NULL, NULL]::text[]",
        "UPDATE instance SET theme_preset = 'custom', theme_colors = ARRAY['#000000', NULL]",
        "UPDATE instance SET theme_preset = 'custom', theme_colors = ARRAY[['#000000', '#000000']]",
        "UPDATE instance SET theme_preset = 'custom', theme_colors = '[0:1]={#000000,#000000}'::text[]",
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
                bytes: (method == "PUT").then(|| ("image/png", png(32, 32))),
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
    let mut broken = png(32, 32);
    broken.truncate(40);
    let r = upload(&state, &admin, "image/png", broken).await;
    assert_eq!(r.status, 422, "{}", r.raw);
    // Plus de 512 Kio : refuse avant tout decodage.
    let mut big = png(4, 4);
    big.resize(512 * 1024 + 1, 0);
    let r = upload(&state, &admin, "image/png", big).await;
    assert_eq!(r.status, 413, "{}", r.raw);
    // Plus de 1024 x 1024 (accepte pour un avatar de compte).
    let r = upload(&state, &admin, "image/png", png(1025, 300)).await;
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
        let r = upload(&state, &owner, "image/png", png(32, 32)).await;
        assert_eq!(r.status, 200, "envoi {i} {}", r.raw);
    }
    let r = upload(&state, &owner, "image/png", png(32, 32)).await;
    assert_eq!(r.status, 429, "{}", r.raw);
    assert!(r.retry_after.is_some());
    // Un autre compte n'est pas touche.
    let admin = login(&state, "admin").await;
    let r = upload(&state, &admin, "image/png", png(32, 32)).await;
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
    let r = upload(&state, &owner, "image/png", png(32, 32)).await;
    assert_eq!(r.status, 404, "{}", r.raw);
}

// --- Images construites a la main (APNG, WebP anime, PNG entrelace) ---

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_input = kind.to_vec();
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    out
}

/// Blocs d'un PNG : (type, donnees).
fn chunks(png: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = PNG_SIGNATURE.len();
    while i + 8 <= png.len() {
        let len = u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = png[i + 4..i + 8].try_into().unwrap();
        out.push((kind, png[i + 8..i + 8 + len].to_vec()));
        i += 12 + len;
    }
    out
}

fn ihdr(width: u32, height: u32, interlace: u8) -> Vec<u8> {
    let mut data = width.to_be_bytes().to_vec();
    data.extend_from_slice(&height.to_be_bytes());
    // 8 bits, RGBA, compression 0, filtre 0, entrelacement.
    data.extend_from_slice(&[8, 6, 0, 0, interlace]);
    chunk(b"IHDR", &data)
}

/// Flux zlib sans compression (blocs « stored »).
fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = if raw.is_empty() {
        vec![&[][..]]
    } else {
        raw.chunks(65_535).collect()
    };
    for (i, block) in blocks.iter().enumerate() {
        out.push(u8::from(i + 1 == blocks.len()));
        let len = u16::try_from(block.len()).unwrap();
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// PNG dont l'en-tete annonce 0 x 0.
fn png_zero_size() -> Vec<u8> {
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend(ihdr(0, 0, 0));
    out.extend(chunk(b"IDAT", &zlib_stored(&[])));
    out.extend(chunk(b"IEND", &[]));
    out
}

/// PNG RGBA entrelace (Adam7), `size` x `size`.
fn png_interlaced(size: u32) -> Vec<u8> {
    const PASSES: [(u32, u32, u32, u32); 7] = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ];
    let mut raw = Vec::new();
    for (x0, y0, dx, dy) in PASSES {
        let cols = if size > x0 {
            (size - x0).div_ceil(dx)
        } else {
            0
        };
        let rows = if size > y0 {
            (size - y0).div_ceil(dy)
        } else {
            0
        };
        if cols == 0 || rows == 0 {
            continue;
        }
        // Ligne : octet de filtre (0, aucun) puis les pixels RGBA.
        let mut row = vec![0u8];
        row.extend(std::iter::repeat_n([30u8, 160, 90, 255], cols as usize).flatten());
        for _ in 0..rows {
            raw.extend_from_slice(&row);
        }
    }
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend(ihdr(size, size, 1));
    out.extend(chunk(b"IDAT", &zlib_stored(&raw)));
    out.extend(chunk(b"IEND", &[]));
    out
}

fn fctl(sequence: u32, size: u32) -> Vec<u8> {
    let mut data = sequence.to_be_bytes().to_vec();
    for v in [size, size, 0, 0] {
        data.extend_from_slice(&v.to_be_bytes());
    }
    data.extend_from_slice(&1u16.to_be_bytes());
    data.extend_from_slice(&10u16.to_be_bytes());
    data.extend_from_slice(&[0, 0]);
    chunk(b"fcTL", &data)
}

/// APNG de deux images `size` x `size` (la premiere est l'image par defaut).
fn apng(size: u32) -> Vec<u8> {
    let base = png(size, size);
    let mut idat = Vec::new();
    let mut out = PNG_SIGNATURE.to_vec();
    for (kind, data) in chunks(&base) {
        match &kind {
            b"IHDR" => {
                out.extend(chunk(&kind, &data));
                let mut actl = 2u32.to_be_bytes().to_vec();
                actl.extend_from_slice(&0u32.to_be_bytes());
                out.extend(chunk(b"acTL", &actl));
                out.extend(fctl(0, size));
            }
            b"IDAT" => {
                out.extend(chunk(&kind, &data));
                idat.extend_from_slice(&data);
            }
            b"IEND" => {
                out.extend(fctl(1, size));
                let mut fdat = 2u32.to_be_bytes().to_vec();
                fdat.extend_from_slice(&idat);
                out.extend(chunk(b"fdAT", &fdat));
                out.extend(chunk(&kind, &data));
            }
            _ => out.extend(chunk(&kind, &data)),
        }
    }
    out
}

fn u24(v: u32) -> [u8; 3] {
    let b = v.to_le_bytes();
    [b[0], b[1], b[2]]
}

fn riff_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = kind.to_vec();
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// WebP anime (VP8X + ANIM + deux ANMF) de `size` x `size`.
fn webp_animated(size: u32) -> Vec<u8> {
    let still = webp(size, size);
    // RIFF (12 octets) puis le bloc VP8L complet.
    let frame = &still[12..];
    let mut vp8x = vec![0x12, 0, 0, 0];
    vp8x.extend_from_slice(&u24(size - 1));
    vp8x.extend_from_slice(&u24(size - 1));
    let mut anim = 0u32.to_le_bytes().to_vec();
    anim.extend_from_slice(&0u16.to_le_bytes());
    let mut body = b"WEBP".to_vec();
    body.extend(riff_chunk(b"VP8X", &vp8x));
    body.extend(riff_chunk(b"ANIM", &anim));
    for _ in 0..2 {
        let mut anmf = Vec::new();
        anmf.extend_from_slice(&u24(0));
        anmf.extend_from_slice(&u24(0));
        anmf.extend_from_slice(&u24(size - 1));
        anmf.extend_from_slice(&u24(size - 1));
        anmf.extend_from_slice(&u24(100));
        anmf.push(0);
        anmf.extend_from_slice(frame);
        body.extend(riff_chunk(b"ANMF", &anmf));
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    out.extend(body);
    out
}

/// Lit l'avatar renvoye par un envoi reussi : PNG 256 x 256.
async fn served(state: &AppState, viewer: &Session, upload: &Reply) -> Vec<u8> {
    let url = upload.json()["avatar_url"].as_str().unwrap().to_string();
    let r = send(state, viewer, "GET", &url, None).await;
    assert_eq!(r.status, 200, "{}", r.raw);
    assert_eq!(image::guess_format(&r.bytes).unwrap(), ImageFormat::Png);
    let img = image::load_from_memory(&r.bytes).unwrap();
    assert_eq!((img.width(), img.height()), (256, 256));
    r.bytes
}

#[tokio::test]
async fn avatar_edge_cases_by_http() {
    let (state, _pg) = common::state().await;
    instance(&state).await;
    // Un compte par envoi : la limite de debit n'interfere pas.
    let fresh = || login(&state, "admin");

    // En-tete 0 x 0 : refuse.
    let r = upload(&state, &fresh().await, "image/png", png_zero_size()).await;
    assert_eq!(r.status, 422, "0x0 {}", r.raw);

    // Rapport extreme ou image minuscule : refus avant decodage, message clair.
    for (w, h) in [(1024, 1), (1, 1024), (1024, 255), (15, 15)] {
        let r = upload(&state, &fresh().await, "image/png", png(w, h)).await;
        assert_eq!(r.status, 422, "{w}x{h} {}", r.raw);
        assert_eq!(r.code(), "validation_failed");
        assert!(r.raw.contains("4:1"), "{w}x{h} {}", r.raw);
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM instance_avatar")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(n, 0, "rien d'enregistre");

    let viewer = login(&state, "viewer").await;

    // APNG : premiere image seulement, re-encodee en PNG fixe.
    let data = apng(32);
    assert!(contains(&data, b"acTL") && contains(&data, b"fdAT"));
    let r = upload(&state, &fresh().await, "image/png", data).await;
    assert_eq!(r.status, 200, "APNG {}", r.raw);
    let bytes = served(&state, &viewer, &r).await;
    assert!(!contains(&bytes, b"acTL") && !contains(&bytes, b"fdAT"));

    // WebP anime : premiere image, sortie PNG.
    let data = webp_animated(32);
    assert_eq!(image::guess_format(&data).unwrap(), ImageFormat::WebP);
    let r = upload(&state, &fresh().await, "image/webp", data).await;
    assert_eq!(r.status, 200, "WebP anime {}", r.raw);
    served(&state, &viewer, &r).await;

    // PNG entrelace (Adam7).
    let r = upload(&state, &fresh().await, "image/png", png_interlaced(64)).await;
    assert_eq!(r.status, 200, "PNG entrelace {}", r.raw);
    served(&state, &viewer, &r).await;

    // Polyglotte PNG + HTML : seuls les pixels sont gardes et servis.
    let mut poly = png(32, 32);
    poly.extend_from_slice(b"<html><script>alert(1)</script></html>");
    let r = upload(&state, &fresh().await, "text/html", poly).await;
    assert_eq!(r.status, 200, "polyglotte {}", r.raw);
    let bytes = served(&state, &viewer, &r).await;
    assert!(!contains(&bytes, b"<script"));
    assert!(!contains(&bytes, b"<html"));
}
