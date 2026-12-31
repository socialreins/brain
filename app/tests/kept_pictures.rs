//! Pictures brain keeps its own copy of (`pictures.rs`). A network's picture link is signed and
//! dies in days, and a post under comments is read once ever, so the sync copies the picture
//! into the media store and the Comments page shows brain's link. One loopback mock plays Graph,
//! Threads and the CDN (no real call): a fresh link is copied once and served, an expired or
//! refused link has its post read again and heals, a video file is never kept as a picture, a
//! failure is tried again later, and a Facebook commenter's profile photo is kept the same way.
//! Needs `DATABASE_URL` like the request tests.
#[path = "support/entities.rs"]
mod entities;
#[path = "support/sql.rs"]
mod sql;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use app::{config::Config, connect, state::AppState};

use app::services::inbox;

use app::services::media::Media;

use app::services::meta_inbox;

use app::services::pictures;

use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use app::services::threads_inbox;
use axum::{
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use axum_test::TestServer;
use chrono::Utc;
use object_store::{memory::InMemory, path::Path, ObjectStoreExt};
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:8080";
/// Where the networks' picture links point.
const CDN: &str = "https://cdn.test/";

/// Graph, Threads and the CDN on one port.
#[derive(Default)]
struct Mock {
    /// Every request's path and query, in order.
    calls: Mutex<Vec<(String, String)>>,
    /// What the network says a post is, by id.
    posts: Mutex<HashMap<String, Value>>,
    /// What Graph says a person's picture is, by id.
    faces: Mutex<HashMap<String, Value>>,
}

impl Mock {
    /// Requests whose path starts with `prefix`.
    fn asked(&self, prefix: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|c| c.0.starts_with(prefix)).count()
    }

    /// Reads of a post or a person from the network: everything but the CDN.
    fn reads(&self) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|c| !c.0.starts_with("/cdn/")).count()
    }

    /// Graph calls for a person's picture.
    fn faces_asked(&self) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|c| c.0.ends_with("/picture")).count()
    }
}

/// A plain JPEG of this size.
fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let picture = image::RgbImage::from_pixel(width, height, image::Rgb([200, 80, 40]));
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(picture)
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

async fn handler(State(m): State<Arc<Mock>>, _: Method, uri: Uri, _: Bytes) -> Response {
    let (path, query) = (
        uri.path().to_owned(),
        uri.query().unwrap_or_default().to_owned(),
    );
    m.calls.lock().unwrap().push((path.clone(), query));
    let image = |bytes: Vec<u8>| ([("content-type", "image/jpeg")], bytes).into_response();
    match path.as_str() {
        "/cdn/wide.jpg" => return image(jpeg(1600, 900)),
        "/cdn/fresh.jpg" => return image(jpeg(800, 800)),
        "/cdn/face.jpg" => return image(jpeg(400, 400)),
        // A signed link past its time, as the CDN answers it.
        "/cdn/refused.jpg" => return StatusCode::FORBIDDEN.into_response(),
        "/cdn/down.jpg" => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        "/cdn/clip.mp4" => {
            let mut file = b"\x00\x00\x00\x18ftypmp42".to_vec();
            file.extend([0u8; 64]);
            return ([("content-type", "video/mp4")], file).into_response();
        }
        _ => {}
    }
    let mut parts = path.rsplit('/');
    let last = parts.next().unwrap_or_default().to_owned();
    if last == "picture" {
        let person = parts.next().unwrap_or_default();
        return match m.faces.lock().unwrap().get(person).cloned() {
            Some(face) => Json(face).into_response(),
            None => {
                let body = json!({"error": {"message": "nope", "type": "GraphMethodException", "code": 100}});
                (StatusCode::BAD_REQUEST, Json(body)).into_response()
            }
        };
    }
    match m.posts.lock().unwrap().get(&last).cloned() {
        Some(post) => Json(post).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

struct Env {
    s: TestServer,
    db: DatabaseConnection,
    state: AppState,
    cookie: String,
    mock: Arc<Mock>,
    team: Uuid,
}

async fn env() -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    config.meta.graph_url = base.clone();
    config.threads.graph_url = base.clone();
    // `allow_private` is tests only: it lets the CDN on loopback through, and a picture link
    // on `CDN` (https, as every network's is) is asked of the mock.
    config.media = Media::new(Arc::new(InMemory::new()), true);
    config.media.probe_rewrite = Some((CDN.into(), format!("{base}/cdn/")));
    let db = connect(&config).await.expect("database reachable");
    let state = AppState::new(db.clone(), &config);
    let s = TestServer::new(app::bootstrap::front_blocking(state.clone(), &config));
    let email = format!("{}@example.com", Uuid::now_v7());
    let secret = token::new();
    let b = token::new().into_bytes();
    sql::magic_link(&db, &secret, &email, None, 15 * 60).await;
    let res = s
        .post("/auth/magic")
        .add_header("origin", WEB)
        .add_header("x-forwarded-for", format!("10.{}.{}.{}", b[0], b[1], b[2]))
        .form(&[("token", secret.as_str())])
        .await;
    let cookie = res
        .header("set-cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let team: Uuid = s
        .get("/v1/team")
        .add_header("cookie", cookie.clone())
        .await
        .json::<Value>()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    for provider in ["facebook", "instagram", "threads"] {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, \
             access_token, token_expires_at, meta, created_at) VALUES ($1, $2, $3, $4, 'us', $5, \
             now() + interval '40 days', '{}', now() - interval '30 days')",
            vec![
                Uuid::now_v7().into(),
                team.into(),
                provider.into(),
                // A Page's id is digits, like every Graph id.
                Uuid::new_v4().as_u128().to_string()[..15].to_owned().into(),
                state.cipher.encrypt(b"tok").into(),
            ],
        ))
        .await
        .unwrap();
    }
    Env {
        s,
        db,
        state,
        cookie,
        mock,
        team,
    }
}

impl Env {
    async fn account(&self, provider: &str) -> app::models::SocialAccount {
        entities::account_of(&self.db, self.team, provider).await
    }

    /// Stores a comment by `author` under `root`, as the network's sync would have.
    async fn comment_by(&self, provider: &str, id: &str, root: &str, author: &str) -> Uuid {
        let account = self.account(provider).await;
        let fresh = inbox::Fresh {
            kind: "comment",
            remote_id: id.to_owned(),
            remote_cid: None,
            parent: Some(root.to_owned()),
            root: (Some(root.to_owned()), None),
            convo_id: None,
            author: app::services::connectors::bluesky::Author {
                did: author.to_owned(),
                ..Default::default()
            },
            text: format!("comment {id}"),
            at: Utc::now().fixed_offset(),
            permalink: None,
            story: None,
            button_payload: None,
            attachments: Vec::new(),
        };
        inbox::store(&self.db, &account, fresh, false)
            .await
            .unwrap()
            .unwrap()
            .id
    }

    /// A comment by someone Graph knows no picture of (not a Graph id, so nothing is asked).
    async fn comment(&self, provider: &str, id: &str, root: &str) -> Uuid {
        self.comment_by(provider, id, root, &format!("who-{id}"))
            .await
    }

    /// A post as an older sync left it: read once, with the picture link the network gave then.
    async fn read_before(&self, provider: &str, remote: &str, media_url: &str) {
        let account = self.account(provider).await;
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO inbox_posts (social_account_id, remote_id, text, media_url) \
                 VALUES ($1, $2, 'As it was read', $3)",
                vec![account.id.into(), remote.into(), media_url.into()],
            ))
            .await
            .unwrap();
    }

    /// The record of a picture: (stored name, attempts, due again, last error).
    async fn kept(
        &self,
        provider: &str,
        kind: &str,
        remote: &str,
    ) -> Option<(Option<String>, i32, bool, Option<String>)> {
        let account = self.account(provider).await;
        let row = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT name, attempts, next_try_at IS NOT NULL AS due, last_error \
                 FROM kept_pictures WHERE social_account_id = $1 AND kind = $2 AND remote_id = $3",
                vec![account.id.into(), kind.into(), remote.into()],
            ))
            .await
            .unwrap()?;
        Some((
            row.try_get("", "name").unwrap(),
            row.try_get("", "attempts").unwrap(),
            row.try_get("", "due").unwrap(),
            row.try_get("", "last_error").unwrap(),
        ))
    }

    /// The link the network gave for a post, as the row holds it now.
    async fn network_link(&self, provider: &str, remote: &str) -> Option<String> {
        let account = self.account(provider).await;
        self.db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT media_url FROM inbox_posts WHERE social_account_id = $1 AND remote_id = $2",
                vec![account.id.into(), remote.into()],
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "media_url")
            .unwrap()
    }

    /// The reader's answer for one item.
    async fn shown(&self, item: Uuid) -> Value {
        self.s
            .get(&format!("/v1/inbox-items/{item}"))
            .add_header("cookie", self.cookie.clone())
            .await
            .json()
    }

    /// Brain's link to a kept picture, as a path on this server; panics on any other link.
    fn path_of(&self, link: &Value) -> String {
        let link = link.as_str().unwrap_or_else(|| panic!("no link: {link}"));
        let prefix = format!("{}/pictures/", self.state.site.brain_url);
        assert!(link.starts_with(&prefix), "not brain's own link: {link}");
        link[self.state.site.brain_url.len()..].to_owned()
    }

    fn cdn(&self, file: &str) -> String {
        format!("{CDN}{file}")
    }
}

/// A Facebook post as Graph answers it.
fn facebook_post(text: &str, picture: &str) -> Value {
    json!({"message": text, "full_picture": picture,
        "permalink_url": "https://facebook.test/post", "created_time": "2026-11-20T10:00:00+0000"})
}

/// `s` percent-encoded the way a browser sends a query value.
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[tokio::test]
#[serial]
async fn a_post_picture_is_copied_once_and_served_from_brain() {
    let e = env().await;
    let link = e.cdn("wide.jpg");
    e.mock
        .posts
        .lock()
        .unwrap()
        .insert("101_9".into(), facebook_post("Our summer menu", &link));
    let item = e.comment("facebook", "c1", "101_9").await;
    let account = e.account("facebook").await;
    assert_eq!(meta_inbox::captions(&e.state, &account).await.unwrap(), 1);
    assert_eq!(e.mock.asked("/cdn/wide.jpg"), 1);
    let (name, attempts, due, error) = e.kept("facebook", "post", "101_9").await.unwrap();
    assert!(name.is_some(), "a copy is kept");
    assert_eq!((attempts, due, error), (0, false, None));
    // The reader shows brain's link, not the network's signed one, which the row still holds.
    let shown = e.shown(item).await;
    let path = e.path_of(&shown["post"]["media_url"]);
    assert_eq!(e.network_link("facebook", "101_9").await, Some(link));
    let res = e.s.get(&path).await;
    res.assert_status_ok();
    assert_eq!(res.header("content-type"), "image/jpeg");
    assert_eq!(
        res.header("cache-control"),
        "public, max-age=31536000, immutable"
    );
    assert_eq!(res.header("x-content-type-options"), "nosniff");
    // Small: its longest side fits the thumbnail's.
    let copy = image::load_from_memory(res.as_bytes()).unwrap();
    assert_eq!((copy.width(), copy.height()), (640, 360));
    // The web asks for every post picture through the image proxy: brain reads its own copy from
    // the store rather than fetching itself.
    let link = shown["post"]["media_url"].as_str().unwrap();
    let res =
        e.s.get(&format!("/v1/public/image?url={}", enc(link)))
            .add_header("x-forwarded-for", "10.9.8.7")
            .await;
    res.assert_status_ok();
    assert_eq!(res.header("content-type"), "image/jpeg");
    // Copied once ever: a second pass asks neither the network nor the CDN.
    let reads = e.mock.reads();
    assert_eq!(meta_inbox::captions(&e.state, &account).await.unwrap(), 0);
    assert_eq!((e.mock.reads(), e.mock.asked("/cdn/")), (reads, 1));
    // Only a picture's own name is served.
    for bad in ["/pictures/nope.jpg", "/pictures/posts"] {
        e.s.get(bad).await.assert_status(StatusCode::NOT_FOUND);
    }
    let missing = format!("/pictures/{}.jpg", Uuid::new_v4());
    e.s.get(&missing).await.assert_status(StatusCode::NOT_FOUND);
}

/// The row a sync wrote days ago holds a link past its `oe` time. Nothing asks the CDN for it:
/// the post is read again, once, and the link it gives now is copied.
#[tokio::test]
#[serial]
async fn a_link_past_its_time_has_the_post_read_again_and_heals() {
    let e = env().await;
    let past = format!("{:x}", Utc::now().timestamp() - 2 * 86_400);
    let old = format!("{}?_nc_cat=1&oe={past}&oh=00_x", e.cdn("wide.jpg"));
    e.read_before("facebook", "101_7", &old).await;
    let fresh = e.cdn("fresh.jpg");
    e.mock
        .posts
        .lock()
        .unwrap()
        .insert("101_7".into(), facebook_post("Read again", &fresh));
    let item = e.comment("facebook", "h1", "101_7").await;
    let account = e.account("facebook").await;
    // No caption is due (the post was read), yet its picture is.
    assert_eq!(meta_inbox::captions(&e.state, &account).await.unwrap(), 0);
    assert_eq!(e.mock.asked("/cdn/wide.jpg"), 0, "a dead link is not asked");
    assert_eq!(e.mock.reads(), 1, "one read of the post");
    assert_eq!(e.mock.asked("/cdn/fresh.jpg"), 1);
    assert_eq!(e.network_link("facebook", "101_7").await, Some(fresh));
    let shown = e.shown(item).await;
    assert_eq!(shown["post"]["text"], "Read again");
    e.s.get(&e.path_of(&shown["post"]["media_url"]))
        .await
        .assert_status_ok();
    // Healed: nothing more is asked.
    meta_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!((e.mock.reads(), e.mock.asked("/cdn/")), (1, 1));
}

/// A link with no time in it that the CDN refuses heals the same way, on Threads too.
#[tokio::test]
#[serial]
async fn a_link_the_cdn_refuses_heals_on_threads() {
    let e = env().await;
    e.read_before("threads", "100", &e.cdn("refused.jpg")).await;
    e.mock.posts.lock().unwrap().insert(
        "100".into(),
        json!({"id": "100", "text": "A thread", "media_type": "IMAGE",
            "media_url": e.cdn("fresh.jpg"), "permalink": "https://threads.test/100"}),
    );
    let item = e.comment("threads", "r1", "100").await;
    let account = e.account("threads").await;
    threads_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!(e.mock.asked("/cdn/refused.jpg"), 1);
    assert_eq!(e.mock.reads(), 1, "the post is read again");
    assert_eq!(e.mock.asked("/cdn/fresh.jpg"), 1);
    let shown = e.shown(item).await;
    assert_eq!(shown["post"]["text"], "A thread");
    e.s.get(&e.path_of(&shown["post"]["media_url"]))
        .await
        .assert_status_ok();
}

/// A post the network no longer gives (deleted since) keeps its dead link and is asked for a
/// bounded number of times, never for ever.
#[tokio::test]
#[serial]
async fn a_post_that_is_gone_is_given_up_on() {
    let e = env().await;
    e.read_before("threads", "404", &e.cdn("refused.jpg")).await;
    e.comment("threads", "g1", "404").await;
    let account = e.account("threads").await;
    for _ in 0..6 {
        threads_inbox::captions(&e.state, &account).await.unwrap();
        e.db.execute_unprepared(
            "UPDATE kept_pictures SET next_try_at = now() - interval '1 minute' \
             WHERE next_try_at IS NOT NULL AND remote_id = '404'",
        )
        .await
        .unwrap();
    }
    assert_eq!(e.mock.reads(), 4);
    let (name, attempts, due, error) = e.kept("threads", "post", "404").await.unwrap();
    assert_eq!((name, attempts, due), (None, 4, false));
    assert_eq!(error.as_deref(), Some("read_failed"));
}

/// A row an older sync wrote with a video's own file as its picture: the file is not a picture,
/// the post is read again, and since Instagram still names only the video, none is shown.
#[tokio::test]
#[serial]
async fn a_video_file_is_never_kept_as_a_picture() {
    let e = env().await;
    let clip = e.cdn("clip.mp4");
    e.read_before("instagram", "17900002", &clip).await;
    e.mock.posts.lock().unwrap().insert(
        "17900002".into(),
        json!({"caption": "A reel", "media_type": "VIDEO",
            "media_url": "https://video.test/clip.mp4", "permalink": "https://instagram.test/p/2"}),
    );
    let item = e.comment("instagram", "v1", "17900002").await;
    let account = e.account("instagram").await;
    meta_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!(e.mock.asked("/cdn/clip.mp4"), 1);
    assert_eq!(e.mock.reads(), 1);
    assert_eq!(e.network_link("instagram", "17900002").await, None);
    let shown = e.shown(item).await;
    assert_eq!(shown["post"]["media_url"], Value::Null, "{shown}");
    assert_eq!(shown["post"]["text"], "A reel");
    // Nothing is stored, and nothing is due.
    meta_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!((e.mock.reads(), e.mock.asked("/cdn/")), (1, 1));
}

/// A CDN that is down is not a dead link: the post is not read again, the reader keeps the
/// network's link, and the copy is due later.
#[tokio::test]
#[serial]
async fn a_copy_that_fails_is_tried_again_later_without_a_read() {
    let e = env().await;
    let link = e.cdn("down.jpg");
    e.read_before("facebook", "101_5", &link).await;
    let item = e.comment("facebook", "d1", "101_5").await;
    let account = e.account("facebook").await;
    meta_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!((e.mock.reads(), e.mock.asked("/cdn/down.jpg")), (0, 1));
    let (name, attempts, due, error) = e.kept("facebook", "post", "101_5").await.unwrap();
    assert_eq!((name, attempts, due), (None, 1, true));
    assert_eq!(error.as_deref(), Some("http"));
    assert_eq!(e.shown(item).await["post"]["media_url"], link);
    // Not due yet: the next pass leaves it alone.
    meta_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!(e.mock.asked("/cdn/down.jpg"), 1);
    // After the last attempt it is left alone for good.
    for _ in 0..3 {
        e.db.execute_unprepared(
            "UPDATE kept_pictures SET next_try_at = now() - interval '1 minute' \
             WHERE next_try_at IS NOT NULL AND remote_id = '101_5'",
        )
        .await
        .unwrap();
        meta_inbox::captions(&e.state, &account).await.unwrap();
    }
    assert_eq!(e.mock.asked("/cdn/down.jpg"), 4);
    let (_, attempts, due, _) = e.kept("facebook", "post", "101_5").await.unwrap();
    assert_eq!((attempts, due), (4, false));
}

/// Only posts people commented on lately get a copy: an old thread costs nothing.
#[tokio::test]
#[serial]
async fn a_post_with_no_recent_comment_is_left_alone() {
    let e = env().await;
    e.read_before("facebook", "101_3", &e.cdn("wide.jpg")).await;
    let item = e.comment("facebook", "o1", "101_3").await;
    e.db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE inbox_items SET received_at = now() - interval '31 days' WHERE id = $1",
        vec![item.into()],
    ))
    .await
    .unwrap();
    let account = e.account("facebook").await;
    meta_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!(e.mock.asked("/cdn/"), 0);
    assert!(e.kept("facebook", "post", "101_3").await.is_none());
}

/// A Facebook commenter's profile photo: asked for once with the Page token by the person's id
/// (`/{id}/picture?redirect=false`), kept, and shown on every comment of theirs and their
/// contact. Someone with only Meta's silhouette gets none. Instagram is never asked.
#[tokio::test]
#[serial]
async fn a_facebook_commenters_photo_is_kept_and_shown() {
    let e = env().await;
    e.mock.faces.lock().unwrap().extend([
        (
            "7001".to_owned(),
            json!({"data": {"url": e.cdn("face.jpg"), "is_silhouette": false,
                "height": 160, "width": 160}}),
        ),
        (
            "7002".to_owned(),
            json!({"data": {"url": e.cdn("wide.jpg"), "is_silhouette": true}}),
        ),
    ]);
    let one = e.comment_by("facebook", "a1", "101_1", "7001").await;
    let two = e.comment_by("facebook", "a2", "101_2", "7001").await;
    let plain = e.comment_by("facebook", "a3", "101_1", "7002").await;
    let insta = e.comment_by("instagram", "a4", "17900009", "7001").await;
    for provider in ["facebook", "instagram"] {
        let account = e.account(provider).await;
        meta_inbox::captions(&e.state, &account).await.unwrap();
    }
    assert_eq!(e.mock.faces_asked(), 2, "one call a person, Facebook only");
    let asked = e.mock.calls.lock().unwrap().clone();
    let (path, query) = asked
        .iter()
        .find(|c| c.0.ends_with("/7001/picture"))
        .unwrap();
    assert!(path.ends_with("/7001/picture"));
    assert!(query.contains("redirect=false"), "{query}");
    assert_eq!(e.mock.asked("/cdn/face.jpg"), 1);
    assert_eq!(e.mock.asked("/cdn/wide.jpg"), 0, "a silhouette is not kept");
    let shown = e.shown(one).await;
    let path = e.path_of(&shown["author"]["avatar_url"]);
    assert_eq!(
        e.shown(two).await["author"]["avatar_url"],
        shown["author"]["avatar_url"]
    );
    let res = e.s.get(&path).await;
    res.assert_status_ok();
    let copy = image::load_from_memory(res.as_bytes()).unwrap();
    assert_eq!((copy.width(), copy.height()), (160, 160));
    assert_eq!(e.shown(plain).await["author"]["avatar_url"], Value::Null);
    assert_eq!(e.shown(insta).await["author"]["avatar_url"], Value::Null);
    // The contact carries it too.
    let contact =
        e.db.query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT c.avatar_url FROM contacts c JOIN inbox_items i ON i.contact_id = c.id \
             WHERE i.id = $1",
            vec![one.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    let on_contact: Option<String> = contact.try_get("", "avatar_url").unwrap();
    assert_eq!(
        on_contact.as_deref(),
        shown["author"]["avatar_url"].as_str()
    );
    // A later comment by the same person gets the kept photo with no call at all.
    let later = e.comment_by("facebook", "a5", "101_2", "7001").await;
    let account = e.account("facebook").await;
    meta_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!((e.mock.faces_asked(), e.mock.asked("/cdn/")), (2, 1));
    assert_eq!(
        e.shown(later).await["author"]["avatar_url"],
        shown["author"]["avatar_url"]
    );
    // A month on, the person still comments: the photo is asked for again and replaced.
    e.db.execute_unprepared(
        "UPDATE kept_pictures SET next_try_at = now() - interval '1 minute' \
         WHERE kind = 'avatar' AND remote_id = '7001'",
    )
    .await
    .unwrap();
    meta_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!(e.mock.asked("/cdn/face.jpg"), 2);
    let renewed = e.shown(one).await["author"]["avatar_url"].clone();
    assert_ne!(renewed, shown["author"]["avatar_url"]);
    e.s.get(&e.path_of(&renewed)).await.assert_status_ok();
}

/// The photo on the comment `id`, which comes a moment after its follow-up.
async fn photo_of(e: &Env, id: Uuid) -> Value {
    for _ in 0..100 {
        let photo = e.shown(id).await["author"]["avatar_url"].clone();
        if photo.is_string() {
            return photo;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no photo came");
}

/// A comment that arrives by webhook gets its author's photo right after, not an hour later.
#[tokio::test]
#[serial]
async fn a_webhook_comment_gets_its_authors_photo_in_the_follow_up() {
    let e = env().await;
    e.mock.faces.lock().unwrap().insert(
        "7003".to_owned(),
        json!({"data": {"url": e.cdn("face.jpg"), "is_silhouette": false}}),
    );
    let id = e.comment_by("facebook", "w1", "101_1", "7003").await;
    let account = e.account("facebook").await;
    let item = stored_item(&e.db, id).await;
    meta_inbox::follow_up(&e.state, vec![(account.clone(), item.clone())]).await;
    let first = photo_of(&e, id).await;
    e.path_of(&first);
    // The person is known now: their next comment asks nobody.
    let calls = e.mock.calls.lock().unwrap().len();
    let next = e.comment_by("facebook", "w2", "101_1", "7003").await;
    let item = stored_item(&e.db, next).await;
    meta_inbox::follow_up(&e.state, vec![(account, item)]).await;
    assert_eq!(photo_of(&e, next).await, first);
    assert_eq!(e.mock.calls.lock().unwrap().len(), calls);
}

/// The hourly sweep deletes a stored picture no row names (its account was removed, the photo was
/// replaced) and keeps every one that a row names.
#[tokio::test]
#[serial]
async fn the_sweep_deletes_only_pictures_no_row_names() {
    let e = env().await;
    e.mock
        .posts
        .lock()
        .unwrap()
        .insert("101_9".into(), facebook_post("Kept", &e.cdn("wide.jpg")));
    e.comment("facebook", "s1", "101_9").await;
    let account = e.account("facebook").await;
    meta_inbox::captions(&e.state, &account).await.unwrap();
    let (name, ..) = e.kept("facebook", "post", "101_9").await.unwrap();
    let kept = Path::from(format!("pictures/{}", name.unwrap()));
    let orphan = Path::from(format!("pictures/{}.jpg", Uuid::new_v4()));
    let store = &e.state.media.store;
    store.put(&orphan, jpeg(8, 8).into()).await.unwrap();
    // Too young to judge: a copy is stored a moment before its row is written.
    let hour = std::time::Duration::from_secs(3600);
    assert_eq!(pictures::sweep(&e.state, hour).await.unwrap(), 0);
    assert!(store.head(&orphan).await.is_ok());
    assert_eq!(
        pictures::sweep(&e.state, std::time::Duration::ZERO)
            .await
            .unwrap(),
        1
    );
    assert!(store.head(&orphan).await.is_err());
    assert!(store.head(&kept).await.is_ok());
    // Its row goes (with its account, by cascade): the next sweep takes the file.
    e.db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM kept_pictures WHERE social_account_id = $1",
        vec![account.id.into()],
    ))
    .await
    .unwrap();
    assert_eq!(
        pictures::sweep(&e.state, std::time::Duration::ZERO)
            .await
            .unwrap(),
        1
    );
    assert!(store.head(&kept).await.is_err());
}

/// A file the store lost (a disk that was not kept across a deploy): the link answers 404, its
/// record goes, and the next pass makes the copy again.
#[tokio::test]
#[serial]
async fn a_picture_the_store_lost_is_copied_again() {
    let e = env().await;
    e.mock
        .posts
        .lock()
        .unwrap()
        .insert("101_9".into(), facebook_post("Kept", &e.cdn("wide.jpg")));
    let item = e.comment("facebook", "l1", "101_9").await;
    let account = e.account("facebook").await;
    meta_inbox::captions(&e.state, &account).await.unwrap();
    let first = e.shown(item).await["post"]["media_url"].clone();
    let (name, ..) = e.kept("facebook", "post", "101_9").await.unwrap();
    let file = Path::from(format!("pictures/{}", name.unwrap()));
    e.state.media.store.delete(&file).await.unwrap();
    e.s.get(&e.path_of(&first))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    assert!(e.kept("facebook", "post", "101_9").await.is_none());
    // Until then the reader falls back to the network's link.
    assert_eq!(e.shown(item).await["post"]["media_url"], e.cdn("wide.jpg"));
    meta_inbox::captions(&e.state, &account).await.unwrap();
    let again = e.shown(item).await["post"]["media_url"].clone();
    assert_ne!(again, first);
    e.s.get(&e.path_of(&again)).await.assert_status_ok();
}

/// The stored item `id`, as the model the application passes around.
async fn stored_item(db: &app::database::DatabaseConnection, id: Uuid) -> app::models::InboxItem {
    use app::database::ConnectionTrait;
    let row = db
        .query_one_raw(app::database::Statement::from_sql_and_values(
            app::database::DbBackend::Postgres,
            "SELECT * FROM inbox_items WHERE id = $1",
            [id.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    app::models::InboxItem::from_result(&row).unwrap()
}
