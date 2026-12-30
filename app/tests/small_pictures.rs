//! The small copies of uploaded pictures (`Media::small`): made on first view in a few fixed sizes,
//! kept beside the upload, shown only while the upload may be, and deleted with it. Needs
//! `DATABASE_URL` like the request tests.
#[path = "support/sql.rs"]
mod sql;
use std::{future::IntoFuture, sync::Arc, time::Duration};

use app::database::{ConnectionTrait, DatabaseConnection};
use app::services::media::{self, Media};
use app::{config::Config, connect, state::AppState};
use axum::{extract::State, http::StatusCode, routing::get, Router};
use axum_test::{TestResponse, TestServer};
use futures_util::TryStreamExt;
use object_store::{
    local::LocalFileSystem, memory::InMemory, path::Path, ObjectStore, ObjectStoreExt,
};
use serde_json::Value;
use serial_test::serial;
use socialreins_core::token;
use uuid::Uuid;

/// Where a sign-in is posted from: brain's own page. Everything else comes from the web app.
const SIGN_IN: &str = "http://localhost:8080";
const WEB: &str = "http://localhost:3000";
const BRAIN: &str = "https://brain.test";

struct Env {
    s: TestServer,
    db: DatabaseConnection,
    state: AppState,
    cookie: String,
    team: Uuid,
}

async fn env(store: Arc<dyn ObjectStore>) -> Env {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    // `allow_private` is tests only: the image proxy may ask a mock on loopback.
    config.media = Media::new(store, true);
    let db = connect(&config).await.expect("database reachable");
    let mut state = AppState::new(db.clone(), &config);
    state.media = state.media.clone().linked(BRAIN, state.cipher.clone());
    let s = TestServer::new(app::bootstrap::front_blocking(state.clone(), &config));
    let secret = token::new();
    let email = format!("{}@example.com", Uuid::now_v7());
    sql::magic_link(&db, &secret, &email, None, 15 * 60).await;
    let res = s
        .post("/auth/magic")
        .add_header("origin", SIGN_IN)
        .add_header("x-forwarded-for", someone())
        .form(&[("token", secret.as_str())])
        .await;
    let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let team = s.get("/v1/team").add_header("cookie", cookie.clone()).await;
    let team = team.json::<Value>()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    Env {
        s,
        db,
        state,
        cookie,
        team,
    }
}

/// An address of its own, so no limit per IP is shared between tests.
fn someone() -> String {
    let b = *Uuid::new_v4().as_bytes();
    format!("10.{}.{}.{}", b[0], b[1], b[2])
}

impl Env {
    /// Uploads `bytes`; the path of its link and its key in the store.
    async fn upload(&self, bytes: Vec<u8>) -> (String, String) {
        let res = self
            .s
            .post("/v1/uploads")
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .content_type("application/octet-stream")
            .bytes(bytes.into())
            .await;
        res.assert_status(StatusCode::CREATED);
        let up = res.json::<Value>();
        let path = up["url"].as_str().unwrap().strip_prefix(BRAIN).unwrap();
        let key = format!("uploads/{}/{}", self.team, up["id"].as_str().unwrap());
        (path.to_owned(), key)
    }

    /// The upload at `path` through the image proxy, at size `w`.
    async fn proxied(&self, path: &str, w: &str) -> TestResponse {
        self.s
            .get(&format!("/v1/public/image?url={BRAIN}{path}&w={w}"))
            .add_header("x-forwarded-for", someone())
            .await
    }

    /// Every key under the team's uploads, in order.
    async fn stored(&self) -> Vec<String> {
        let under = Path::from(format!("uploads/{}", self.team));
        let all: Vec<_> = self
            .state
            .media
            .store
            .list(Some(&under))
            .try_collect()
            .await
            .unwrap();
        let mut keys: Vec<_> = all.iter().map(|m| m.location.to_string()).collect();
        keys.sort();
        keys
    }

    async fn run(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }
}

/// A picture with enough detail that a smaller copy of it is much smaller.
fn detailed(w: u32, h: u32) -> image::RgbImage {
    let mut seed = 0x9E37_79B9u32;
    image::RgbImage::from_fn(w, h, |x, y| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let noise = (seed >> 27) as u8;
        image::Rgb([(x / 9) as u8 / 2 + noise, (y / 9) as u8 / 2 + noise, noise])
    })
}

fn encoded(picture: impl Into<image::DynamicImage>, format: image::ImageFormat) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    picture.into().write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    encoded(detailed(w, h), image::ImageFormat::Jpeg)
}

fn size(res: &TestResponse) -> (u32, u32) {
    let picture = image::load_from_memory(res.as_bytes()).unwrap();
    (picture.width(), picture.height())
}

#[tokio::test]
#[serial]
async fn an_upload_is_shown_small_in_fixed_sizes_and_never_changed() {
    let e = env(Arc::new(InMemory::new())).await;
    let photo = jpeg(1600, 1200);
    let (path, key) = e.upload(photo.clone()).await;
    // Uploading makes nothing: the copies come with the first view.
    assert_eq!(e.stored().await, [key.as_str()]);
    for (w, dimensions) in [
        ("480", (640, 480)),
        ("160", (213, 160)),
        ("1200", (1600, 1200)),
    ] {
        let direct = e.s.get(&format!("{path}?w={w}")).await;
        direct.assert_status_ok();
        assert_eq!(direct.header("content-type"), "image/jpeg");
        // As for the file: a link that stops working stops at once.
        assert_eq!(direct.header("cache-control"), "no-store");
        assert_eq!(direct.header("x-content-type-options"), "nosniff");
        if w == "1200" {
            // Hardly smaller than the file, so the file itself.
            assert_eq!(direct.as_bytes(), &photo[..]);
            continue;
        }
        assert_eq!(size(&direct), dimensions);
        assert!(direct.as_bytes().len() * 2 < photo.len());
        let proxied = e.proxied(&path, w).await;
        proxied.assert_status_ok();
        assert_eq!(proxied.as_bytes(), direct.as_bytes());
        // No longer than the proxy lets any picture stay.
        assert_eq!(
            proxied.header("cache-control"),
            "public, max-age=3600, immutable"
        );
        assert_eq!(
            proxied.header("content-security-policy"),
            "default-src 'none'; sandbox"
        );
    }
    let copies = ["", ".w1200", ".w160", ".w480"].map(|end| format!("{key}{end}"));
    assert_eq!(e.stored().await, copies);
    // Any other size is as if it was not asked for: the file, and nothing new is kept.
    for w in [
        "161",
        "0",
        "-160",
        "160.0",
        " 160",
        "99999999999",
        "abc",
        "",
    ] {
        let res = e.s.get(&path).add_query_param("w", w).await;
        res.assert_status_ok();
        assert_eq!(res.as_bytes(), &photo[..], "{w}");
    }
    assert_eq!(e.stored().await, copies);
    // The file is as it was, asked for as before, with a range too.
    assert_eq!(e.s.get(&path).await.as_bytes(), &photo[..]);
    let part = e.s.get(&path).add_header("range", "bytes=0-9").await;
    part.assert_status(StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.as_bytes(), &photo[..10]);
}

#[tokio::test]
#[serial]
async fn many_viewers_at_once_share_one_conversion() {
    let store = Arc::new(InMemory::new());
    let e = env(store.clone()).await;
    let (path, key) = e.upload(jpeg(1600, 1200)).await;
    let ask = |i: usize| e.s.get(&path).add_query_param("w", ["480", "160"][i % 2]);
    let all = futures_util::future::join_all((0..24).map(|i| ask(i).into_future())).await;
    for (i, res) in all.iter().enumerate() {
        assert_eq!(size(res), [(640, 480), (213, 160)][i % 2]);
    }
    // The store numbers its writes: the upload, then each of the three copies once.
    let written = |at: String| {
        let store = store.clone();
        async move {
            let tag = store.head(&Path::from(at)).await.unwrap().e_tag.unwrap();
            tag.trim_matches('"').parse::<usize>().unwrap()
        }
    };
    store.put(&Path::from("probe"), "x".into()).await.unwrap();
    let writes = written("probe".into()).await - written(key).await;
    assert_eq!(writes, 4);
}

#[tokio::test]
#[serial]
async fn a_picture_a_small_jpeg_would_change_is_shown_as_it_is() {
    let e = env(Arc::new(InMemory::new())).await;
    let clear = image::RgbaImage::from_fn(900, 900, |x, y| {
        image::Rgba([(x * y) as u8, y as u8, 9, if x < 450 { 0 } else { 255 }])
    });
    let mut broken = jpeg(1600, 1200);
    broken.truncate(300);
    let mut gif = b"GIF89a".to_vec();
    gif.resize(5000, 7);
    for (what, file, tried) in [
        ("see-through", encoded(clear, image::ImageFormat::Png), true),
        ("broken", broken, true),
        ("small", jpeg(120, 90), true),
        ("a GIF", gif, false),
    ] {
        let (path, key) = e.upload(file.clone()).await;
        for _ in 0..2 {
            let res = e.s.get(&format!("{path}?w=160")).await;
            res.assert_status_ok();
            assert_eq!(res.as_bytes(), &file[..], "{what}");
        }
        // Remembered with an empty copy, so the file is decoded once, not on every view.
        let copy = e.state.media.read(&format!("{key}.w160")).await;
        assert_eq!(copy.ok(), tried.then(Vec::new), "{what}");
    }
}

/// Whoever could not get the file cannot get its copy, on disk and in a bucket alike.
#[tokio::test]
#[serial]
async fn a_copy_is_shown_and_kept_no_longer_than_its_upload() {
    let dir = std::env::temp_dir().join(format!("small-pictures-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let disk = LocalFileSystem::new_with_prefix(&dir).unwrap();
    let stores: [Arc<dyn ObjectStore>; 2] = [
        Arc::new(InMemory::new()),
        Arc::new(disk.with_automatic_cleanup(true)),
    ];
    for store in stores {
        let e = env(store).await;
        let none = |path: String| {
            let e = &e;
            async move {
                for w in ["480", "160"] {
                    let direct = e.s.get(&format!("{path}?w={w}")).await;
                    direct.assert_status_not_found();
                    let proxied = e.proxied(&path, w).await;
                    assert_ne!(proxied.status_code(), 200);
                }
            }
        };
        let see = |path: String| {
            let e = &e;
            async move {
                let res = e.s.get(&format!("{path}?w=480")).await;
                assert_eq!(size(&res), (640, 480));
            }
        };

        // The sweep deletes an old upload no post needs, and its copies at once.
        let (path, key) = e.upload(jpeg(1600, 1200)).await;
        see(path.clone()).await;
        assert_eq!(e.stored().await.len(), 4);
        // Before that, neither the orphans' sweep nor a copy's own name touches or shows anything.
        e.state
            .media
            .release_orphans(&e.db, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(e.stored().await.len(), 4);
        let team = e.team;
        e.run(&format!(
            "UPDATE media_uploads SET created_at = now() - interval '25 hours' \
             WHERE team_id = '{team}'"
        ))
        .await;
        e.state
            .media
            .release_uploads(&e.db, media::UPLOAD_HOURS, false)
            .await
            .unwrap();
        assert_eq!(e.stored().await, [""; 0], "{key}");
        none(path).await;

        // An upload whose row is gone (its team was deleted) is not shown at once, and the
        // orphans' sweep deletes the file with its copies.
        let (path, _) = e.upload(jpeg(1600, 1200)).await;
        let (other, kept) = e.upload(jpeg(1200, 1600)).await;
        see(path.clone()).await;
        e.s.get(&format!("{other}?w=480")).await.assert_status_ok();
        assert_eq!(e.stored().await.len(), 8);
        e.run(&format!(
            "DELETE FROM media_uploads WHERE team_id = '{team}' AND storage_key <> '{kept}'"
        ))
        .await;
        none(path).await;
        e.state
            .media
            .release_orphans(&e.db, Duration::ZERO)
            .await
            .unwrap();
        let left = e.stored().await;
        assert_eq!(left.len(), 4);
        assert!(left.iter().all(|k| k.starts_with(&kept)), "{left:?}");

        // One still uploading has no copy either.
        e.run(&format!(
            "UPDATE media_uploads SET pending = true WHERE storage_key = '{kept}'"
        ))
        .await;
        none(other).await;
        e.run(&format!(
            "DELETE FROM media_uploads WHERE team_id = '{team}'"
        ))
        .await;
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The proxy serves at most 5 MB, so a large photo showed no picture at all. Asked for whole, an
/// upload that large is served as its largest copy; any other host's stays refused.
#[tokio::test]
#[serial]
async fn an_upload_too_large_for_the_proxy_is_shown_as_its_largest_copy() {
    let e = env(Arc::new(InMemory::new())).await;
    // Noise as a PNG is about its pixels: over 5 MB.
    let photo = encoded(detailed(2800, 2100), image::ImageFormat::Png);
    assert!(photo.len() > media::PROXY_BYTES, "{}", photo.len());
    let (path, _) = e.upload(photo.clone()).await;
    // Brain's own public address, as the proxy sees it from outside.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let file =
        |State(photo): State<bytes::Bytes>| async { ([("content-type", "image/png")], photo) };
    let brain = Router::new()
        .route("/{*any}", get(file))
        .with_state(bytes::Bytes::from(photo));
    tokio::spawn(async move { axum::serve(listener, brain).await });
    let ask = |url: String| {
        e.s.get("/v1/public/image")
            .add_query_param("url", url)
            .add_header("x-forwarded-for", someone())
    };
    let res = ask(format!("{base}{path}")).await;
    res.assert_status_ok();
    assert_eq!(size(&res), (1600, 1200));
    let elsewhere = ask(format!("{base}/photo.png")).await;
    elsewhere.assert_status(StatusCode::PAYLOAD_TOO_LARGE);
}
