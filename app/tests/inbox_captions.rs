//! The post a comment or mention sits under: its caption is read once per post, kept in
//! `inbox_posts`, and shown above the comment. Facebook, Instagram, Threads, LinkedIn and YouTube
//! each against their own mock (no real call): the caption is read once for two comments on one
//! post, a read that fails leaves the comment as it arrived and is tried again, and the reader
//! shows the caption. X gives no caption (see `x_inbox::read_mentions`), so nothing is read for it.
//! Needs `DATABASE_URL` like the request tests.
#[path = "support/cut.rs"]
mod cut;
#[path = "support/entities.rs"]
mod entities;
#[path = "support/sql.rs"]
mod sql;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use app::{config::Config, connect, state::AppState};

use app::services::inbox;

use app::services::linkedin_inbox;

use app::services::meta_inbox;

use app::services::threads_inbox;

use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use app::services::youtube_inbox;
use axum::{
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use axum_test::TestServer;
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:8080";

/// Serves every network's caption read from one port. `fail` makes every read answer a refusal.
#[derive(Default)]
struct Mock {
    /// (method, path, query)
    calls: Mutex<Vec<(String, String, String)>>,
    fail: AtomicBool,
    /// Every read gets half an answer.
    cut: AtomicBool,
    /// A per-post answer, by id: what the network says the post is.
    posts: Mutex<HashMap<String, Value>>,
}

impl Mock {
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

fn ago(minutes: i64) -> String {
    (Utc::now() - Duration::minutes(minutes))
        .format("%Y-%m-%dT%H:%M:%S+0000")
        .to_string()
}

async fn handler(State(m): State<Arc<Mock>>, method: Method, uri: Uri, _: Bytes) -> Response {
    let (path, query) = (
        uri.path().to_owned(),
        uri.query().unwrap_or_default().to_owned(),
    );
    m.calls
        .lock()
        .unwrap()
        .push((method.to_string(), path.clone(), query.clone()));
    if m.cut.load(Ordering::SeqCst) {
        return cut::cut();
    }
    if m.fail.load(Ordering::SeqCst) {
        let body = json!({"error": {"message": "nope", "type": "OAuthException", "code": 100}});
        return (StatusCode::BAD_REQUEST, Json(body)).into_response();
    }
    // Graph, Threads and LinkedIn all put the post's id last; LinkedIn percent-encodes its urn.
    let id = path
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .replace("%3A", ":");
    let known = m.posts.lock().unwrap().get(&id).cloned();
    match known {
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
    config.linkedin.api_url = base.clone();
    config.youtube.api_url = format!("{base}/youtube/v3");
    config.linkedin.community_api = true;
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
    for provider in [
        "facebook",
        "instagram",
        "threads",
        "linkedin",
        "youtube",
        "x",
    ] {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, \
             access_token, token_expires_at, meta, created_at) VALUES ($1, $2, $3, $4, 'us', $5, \
             now() + interval '40 days', $6, now() - interval '30 days')",
            vec![
                Uuid::now_v7().into(),
                team.into(),
                provider.into(),
                format!("acct-{provider}").into(),
                state.cipher.encrypt(b"tok").into(),
                json!({"organization": "urn:li:organization:9", "scopes": [
                    "r_organization_social_feed", "w_organization_social_feed"]})
                .into(),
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

    /// Stores a comment (or mention) under `root`, as the network's sync would have.
    async fn comment(&self, provider: &str, id: &str, root: &str) -> Uuid {
        let account = self.account(provider).await;
        let fresh = inbox::Fresh {
            kind: "comment",
            remote_id: id.to_owned(),
            remote_cid: None,
            parent: Some(root.to_owned()),
            root: (Some(root.to_owned()), None),
            convo_id: None,
            author: app::services::connectors::bluesky::Author {
                did: format!("who-{id}"),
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

    /// A post of ours published to `provider`'s account as `remote`, with these media links.
    async fn published(&self, provider: &str, remote: &str, body: &str, media: Value) -> Uuid {
        let account = self.account(provider).await;
        let post = Uuid::now_v7();
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "WITH p AS (INSERT INTO posts (id, team_id, social_set_id, platform, body, status, \
                 media, published_at) SELECT $1, $2, s.id, $3, $4, 'published', $5, now() \
                 FROM social_sets s WHERE s.team_id = $2 LIMIT 1 RETURNING id) \
                 INSERT INTO post_targets (id, post_id, social_account_id, status, remote_id, \
                 published_at) SELECT gen_random_uuid(), p.id, $6, 'published', $7, now() FROM p",
                vec![
                    post.into(),
                    self.team.into(),
                    provider.into(),
                    body.into(),
                    media.into(),
                    account.id.into(),
                    remote.into(),
                ],
            ))
            .await
            .unwrap();
        post
    }

    /// The post's cached caption, if any: (text, url, attempts, due).
    async fn caption(
        &self,
        provider: &str,
        remote: &str,
    ) -> Option<(String, Option<String>, i32, bool)> {
        let account = self.account(provider).await;
        let row = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT text, url, attempts, next_try_at IS NOT NULL AS due FROM inbox_posts \
                 WHERE social_account_id = $1 AND remote_id = $2",
                vec![account.id.into(), remote.into()],
            ))
            .await
            .unwrap()?;
        Some((
            row.try_get("", "text").unwrap(),
            row.try_get("", "url").unwrap(),
            row.try_get("", "attempts").unwrap(),
            row.try_get("", "due").unwrap(),
        ))
    }

    /// The reader's answer for one item.
    async fn shown(&self, item: Uuid) -> Value {
        self.s
            .get(&format!("/v1/inbox-items/{item}"))
            .add_header("cookie", self.cookie.clone())
            .await
            .json()
    }

    async fn retry_now(&self, provider: &str, remote: &str) {
        let account = self.account(provider).await;
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE inbox_posts SET next_try_at = now() - interval '1 minute' \
                 WHERE social_account_id = $1 AND remote_id = $2",
                vec![account.id.into(), remote.into()],
            ))
            .await
            .unwrap();
    }
}

/// A post as each network answers it: Graph's `message`, Instagram's `caption`, Threads' `text`,
/// LinkedIn's `commentary`.
fn post(id: &str, text: &str, url: &str) -> Value {
    json!({
        "id": id,
        "message": text,
        "caption": text,
        "text": text,
        "commentary": text,
        "created_time": ago(120),
        "timestamp": ago(120),
        "permalink_url": url,
        "permalink": url,
        "full_picture": "https://img.test/p.jpg",
        "media_url": "https://img.test/p.jpg",
    })
}

#[tokio::test]
#[serial]
async fn facebook_reads_the_post_once_for_two_comments_and_the_reader_shows_it() {
    let e = env().await;
    e.mock.posts.lock().unwrap().insert(
        "101_9".into(),
        post("101_9", "Our summer menu", "https://facebook.test/101_9"),
    );
    let one = e.comment("facebook", "c1", "101_9").await;
    let two = e.comment("facebook", "c2", "101_9").await;
    let account = e.account("facebook").await;
    let read = meta_inbox::captions(&e.state, &account).await.unwrap();
    assert_eq!(read, 1, "one read for the one post");
    assert_eq!(e.mock.count(), 1);
    let (text, url, attempts, due) = e.caption("facebook", "101_9").await.unwrap();
    assert_eq!(text, "Our summer menu");
    assert_eq!(url.as_deref(), Some("https://facebook.test/101_9"));
    assert_eq!((attempts, due), (0, false));
    // A second pass reads nothing: the post is read once ever.
    assert_eq!(meta_inbox::captions(&e.state, &account).await.unwrap(), 0);
    assert_eq!(e.mock.count(), 1);
    for item in [one, two] {
        let shown = e.shown(item).await;
        assert_eq!(shown["post"]["text"], "Our summer menu", "{shown}");
        assert_eq!(shown["post"]["url"], "https://facebook.test/101_9");
        assert_eq!(shown["post"]["remote_id"], "101_9");
    }
}

/// A post published here keeps the addresses its media was read from (a share link to a video
/// file, a signed link that expires): none of them is shown. Its picture is the one the network
/// gives, read once like any caption, and only for a post that has media at all.
#[tokio::test]
#[serial]
async fn our_own_post_shows_the_networks_picture_never_its_source_link() {
    let e = env().await;
    let source = "https://files.test/download?id=clip&export=download";
    let video = e
        .published("facebook", "201_1", "Our launch film", json!([source]))
        .await;
    let words = e
        .published("facebook", "201_2", "Words only", json!([]))
        .await;
    e.mock.posts.lock().unwrap().insert(
        "201_1".into(),
        post("201_1", "As Facebook has it", "https://facebook.test/201_1"),
    );
    let on_video = e.comment("facebook", "o1", "201_1").await;
    let on_words = e.comment("facebook", "o2", "201_2").await;
    // Before the read: ours, with its text, and no picture rather than the source link.
    let shown = e.shown(on_video).await;
    assert_eq!(shown["post"]["id"], video.to_string(), "{shown}");
    assert_eq!(shown["post"]["media_url"], Value::Null);
    let account = e.account("facebook").await;
    assert_eq!(meta_inbox::captions(&e.state, &account).await.unwrap(), 1);
    // One read: the post with media. The one without has no picture to ask for.
    assert_eq!(e.mock.count(), 1);
    assert!(e.caption("facebook", "201_2").await.is_none());
    let shown = e.shown(on_video).await;
    assert_eq!(shown["post"]["id"], video.to_string());
    assert_eq!(shown["post"]["text"], "Our launch film");
    assert_eq!(shown["post"]["media_url"], "https://img.test/p.jpg");
    let shown = e.shown(on_words).await;
    assert_eq!(shown["post"]["id"], words.to_string());
    assert_eq!(shown["post"]["media_url"], Value::Null);
    // Read once ever.
    assert_eq!(meta_inbox::captions(&e.state, &account).await.unwrap(), 0);
    assert_eq!(e.mock.count(), 1);
}

/// LinkedIn gives no picture with a post, so nothing is read for one of ours.
#[tokio::test]
#[serial]
async fn linkedin_reads_nothing_for_our_own_post() {
    let e = env().await;
    let urn = "urn:li:share:88";
    e.published("linkedin", urn, "Ours", json!(["https://files.test/a.jpg"]))
        .await;
    e.comment("linkedin", "lo1", urn).await;
    let account = e.account("linkedin").await;
    assert_eq!(
        linkedin_inbox::captions(&e.state, &account).await.unwrap(),
        0
    );
    assert_eq!(e.mock.count(), 0);
}

#[tokio::test]
#[serial]
async fn instagram_reads_the_media_caption_once() {
    let e = env().await;
    e.mock.posts.lock().unwrap().insert(
        "17900001".into(),
        post("17900001", "Golden hour", "https://instagram.test/p/1"),
    );
    e.comment("instagram", "ig1", "17900001").await;
    e.comment("instagram", "ig2", "17900001").await;
    let account = e.account("instagram").await;
    assert_eq!(meta_inbox::captions(&e.state, &account).await.unwrap(), 1);
    assert_eq!(e.mock.count(), 1);
    assert_eq!(
        e.caption("instagram", "17900001").await.unwrap().0,
        "Golden hour"
    );
}

#[tokio::test]
#[serial]
async fn threads_reads_the_thread_text_once() {
    let e = env().await;
    e.mock.posts.lock().unwrap().insert(
        "100".into(),
        post("100", "A thread of ours", "https://threads.test/100"),
    );
    e.comment("threads", "r1", "100").await;
    e.comment("threads", "r2", "100").await;
    let account = e.account("threads").await;
    assert_eq!(
        threads_inbox::captions(&e.state, &account).await.unwrap(),
        1
    );
    assert_eq!(e.mock.count(), 1);
    let (text, url, ..) = e.caption("threads", "100").await.unwrap();
    assert_eq!(text, "A thread of ours");
    assert_eq!(url.as_deref(), Some("https://threads.test/100"));
}

#[tokio::test]
#[serial]
async fn linkedin_reads_the_post_by_its_urn() {
    let e = env().await;
    let urn = "urn:li:share:7";
    e.mock.posts.lock().unwrap().insert(
        urn.into(),
        post(urn, "A LinkedIn post", "https://linkedin.test/7"),
    );
    e.comment("linkedin", "l1", urn).await;
    e.comment("linkedin", "l2", urn).await;
    let account = e.account("linkedin").await;
    assert_eq!(
        linkedin_inbox::captions(&e.state, &account).await.unwrap(),
        1
    );
    assert_eq!(e.mock.count(), 1);
    assert_eq!(
        e.caption("linkedin", urn).await.unwrap().0,
        "A LinkedIn post"
    );
}

#[tokio::test]
#[serial]
async fn youtube_takes_the_caption_from_the_video_it_already_read() {
    let e = env().await;
    // A video id of this run's own: the table is shared with every other test.
    let video = format!("Ugx{}", Uuid::now_v7().simple());
    e.comment("youtube", "y1", &video).await;
    e.comment("youtube", "y2", &video).await;
    e.db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO youtube_videos (video_id, title, description, thumbnail) \
         VALUES ($1, 'How we brew', 'The whole method, in five minutes.', \
         'https://img.test/y.jpg')",
        vec![video.clone().into()],
    ))
    .await
    .unwrap();
    let account = e.account("youtube").await;
    assert_eq!(
        youtube_inbox::captions(&e.state, &account).await.unwrap(),
        1
    );
    // No call: the title and description were already read.
    assert_eq!(e.mock.count(), 0);
    let (text, url, ..) = e.caption("youtube", &video).await.unwrap();
    assert_eq!(text, "How we brew\n\nThe whole method, in five minutes.");
    assert_eq!(
        url,
        Some(format!("https://www.youtube.com/watch?v={video}"))
    );
}

#[tokio::test]
#[serial]
async fn a_failed_read_leaves_the_comment_and_is_tried_again() {
    let e = env().await;
    e.mock.posts.lock().unwrap().insert(
        "101_9".into(),
        post("101_9", "Our summer menu", "https://facebook.test/101_9"),
    );
    e.mock.fail.store(true, Ordering::SeqCst);
    let item = e.comment("facebook", "c1", "101_9").await;
    let account = e.account("facebook").await;
    assert_eq!(meta_inbox::captions(&e.state, &account).await.unwrap(), 0);
    // The comment is intact and shows no caption, rather than a guessed one.
    let shown = e.shown(item).await;
    assert_eq!(shown["text"], "comment c1");
    assert!(shown.get("post").is_none(), "{shown}");
    // The failure is recorded, and due later.
    let (text, _, attempts, due) = e.caption("facebook", "101_9").await.unwrap();
    assert_eq!(text, "");
    assert_eq!(attempts, 1);
    assert!(due, "a failed read is due again");
    // Due now, and the network answers: the caption lands and the comment is unchanged.
    e.mock.fail.store(false, Ordering::SeqCst);
    e.retry_now("facebook", "101_9").await;
    assert_eq!(meta_inbox::captions(&e.state, &account).await.unwrap(), 1);
    assert_eq!(
        e.caption("facebook", "101_9").await.unwrap().0,
        "Our summer menu"
    );
    let shown = e.shown(item).await;
    assert_eq!(shown["post"]["text"], "Our summer menu");
    assert_eq!(shown["text"], "comment c1");
}

#[tokio::test]
#[serial]
async fn x_keeps_no_caption_and_reads_nothing() {
    let e = env().await;
    let item = e.comment("x", "x1", "900").await;
    // Nothing in the X poll reads a post's text (`x_inbox::read_mentions`): the caption stays empty.
    assert!(e.caption("x", "900").await.is_none());
    let shown = e.shown(item).await;
    assert!(shown.get("post").is_none(), "{shown}");
}

/// An empty caption would be kept as the post's text, and the post never read again.
#[tokio::test]
#[serial]
async fn a_caption_that_breaks_off_is_tried_again() {
    let e = env().await;
    for (provider, root) in [
        ("facebook", "101_9"),
        ("instagram", "1789"),
        ("threads", "555"),
        ("linkedin", "urn:li:share:7001"),
    ] {
        let known = post(root, "Our summer menu", "https://post.test/1");
        e.mock.posts.lock().unwrap().insert(root.into(), known);
        e.comment(provider, &format!("c-{provider}"), root).await;
        let account = e.account(provider).await;
        let read = || async {
            match provider {
                "threads" => threads_inbox::captions(&e.state, &account).await,
                "linkedin" => linkedin_inbox::captions(&e.state, &account).await,
                _ => meta_inbox::captions(&e.state, &account).await,
            }
            .unwrap()
        };
        e.mock.cut.store(true, Ordering::SeqCst);
        assert_eq!(read().await, 0, "{provider}");
        assert!(e.caption(provider, root).await.unwrap().3, "{provider}");
        e.mock.cut.store(false, Ordering::SeqCst);
        e.retry_now(provider, root).await;
        assert_eq!(read().await, 1, "{provider}");
        let (text, ..) = e.caption(provider, root).await.unwrap();
        assert_eq!(text, "Our summer menu", "{provider}");
    }
}
