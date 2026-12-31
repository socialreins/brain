//! The YouTube inbox against a mock YouTube (no real call): opt-in settings, the quota-aware poll
//! (cursor, budget, shared budget, quota, no retry, resuming a long sweep), what is stored and
//! shown, replies and moderation, and the 30-day purge. Needs `DATABASE_URL` like the request
//! tests.
#[path = "support/cut.rs"]
mod cut;
#[path = "support/sql.rs"]
mod sql;
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc, Mutex,
};

use app::{config::Config, connect, state::AppState};

use app::services::connectors::youtube::YouTube;

use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use app::services::youtube_inbox;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use axum_test::TestServer;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:3000";
const CHANNEL: &str = "UCus";
const VIDEO: &str = "vid_12345A";

/// Takes a read by its path and query.
type Cut = fn(&str, &str) -> bool;

/// 0 works, 1 quota used up, 2 a server error on every read, 3 YouTube refuses the token, 4
/// comments are off on the video (every write), 5 no answer while it lasts on the channel's name.
#[derive(Default)]
struct Mock {
    mode: AtomicU8,
    /// (method, path, query, body)
    calls: Mutex<Vec<(String, String, String, Value)>>,
    /// Thread pages by `pageToken` ("" is the first).
    pages: Mutex<Vec<(String, Value)>>,
    /// Thread pages of one video, by video id, for the slow pass over older videos.
    videos: Mutex<std::collections::HashMap<String, Value>>,
    replies: Mutex<Value>,
    /// A read whose path and query this takes gets half an answer.
    cut: Mutex<Option<Cut>>,
    /// The channel `channels.list` answers with.
    channel: Mutex<String>,
}

impl Mock {
    fn seen(&self, method: &str, path: &str) -> Vec<(String, Value)> {
        let calls = self.calls.lock().unwrap();
        let hit = calls.iter().filter(|c| c.0 == method && c.1 == path);
        hit.map(|c| (c.2.clone(), c.3.clone())).collect()
    }
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

async fn handler(
    State(m): State<Arc<Mock>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Google's front end refuses a POST without a length, even an empty one.
    if method == Method::POST && !headers.contains_key("content-length") {
        return StatusCode::LENGTH_REQUIRED.into_response();
    }
    let (path, query) = (
        uri.path().to_owned(),
        uri.query().unwrap_or_default().to_owned(),
    );
    let form = || match path.as_str() {
        "/revoke" => String::from_utf8_lossy(&body).into(),
        _ => Value::Null,
    };
    let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| form());
    m.calls
        .lock()
        .unwrap()
        .push((method.to_string(), path.clone(), query.clone(), parsed));
    if m.cut.lock().unwrap().is_some_and(|cut| cut(&path, &query)) {
        return cut::cut();
    }
    match m.mode.load(Ordering::SeqCst) {
        1 => {
            let b = json!({"error": {"code": 403, "message": "quota",
                "errors": [{"reason": "quotaExceeded"}]}});
            return (StatusCode::FORBIDDEN, Json(b)).into_response();
        }
        2 if method == Method::GET => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        3 => return StatusCode::UNAUTHORIZED.into_response(),
        4 if method != Method::GET => {
            let b = json!({"error": {"code": 403, "message": "off",
                "errors": [{"reason": "commentsDisabled"}]}});
            return (StatusCode::FORBIDDEN, Json(b)).into_response();
        }
        _ => {}
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/youtube/v3/commentThreads") => {
            if let Some(video) = query
                .split('&')
                .find_map(|p| p.strip_prefix("videoId="))
            {
                let pages = m.videos.lock().unwrap();
                let page = pages.get(video).cloned().unwrap_or(json!({"items": []}));
                return Json(page).into_response();
            }
            let token = query
                .split('&')
                .find_map(|p| p.strip_prefix("pageToken="))
                .unwrap_or_default()
                .to_owned();
            let pages = m.pages.lock().unwrap();
            let page = pages.iter().find(|(t, _)| *t == token).map(|(_, p)| p.clone());
            Json(page.unwrap_or(json!({"items": []}))).into_response()
        }
        ("GET", "/youtube/v3/comments") => Json(m.replies.lock().unwrap().clone()).into_response(),
        ("GET", "/youtube/v3/videos") => Json(json!({"items": [{"id": VIDEO, "snippet": {
            "title": "My video", "thumbnails": {"medium": {"url": "https://i.ytimg.com/vi/x/mq.jpg"}}}}]}))
        .into_response(),
        ("POST", "/youtube/v3/comments") => {
            Json(json!({"id": "UgxTHREAD1.OURREPLY", "snippet": {}})).into_response()
        }
        ("POST", "/youtube/v3/comments/setModerationStatus") => {
            StatusCode::NO_CONTENT.into_response()
        }
        ("DELETE", "/youtube/v3/comments") => StatusCode::NO_CONTENT.into_response(),
        ("GET", "/youtube/v3/channels") => {
            while m.mode.load(Ordering::SeqCst) == 5 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let channel = m.channel.lock().unwrap().clone();
            Json(json!({"items": [{"id": channel, "snippet": {"title": "New name",
                "customUrl": "@newname",
                "thumbnails": {"medium": {"url": "https://yt3.ggpht.com/new"}}}}]}))
            .into_response()
        }
        // Google says 400 for a token that is already dead.
        ("POST", "/revoke") if String::from_utf8_lossy(&body).contains("dead") => {
            (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_token"}))).into_response()
        }
        ("POST", "/revoke") => Json(json!({})).into_response(),
        ("POST", "/token") => {
            Json(json!({"access_token": "renewed", "expires_in": 3600})).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

struct Env {
    s: TestServer,
    db: DatabaseConnection,
    state: AppState,
    cookie: String,
    mock: Arc<Mock>,
    account: Uuid,
}

fn at(hours_ago: i64) -> String {
    (Utc::now() - Duration::hours(hours_ago)).to_rfc3339()
}

fn comment(id: &str, author: &str, text: &str, hours_ago: i64, parent: Option<&str>) -> Value {
    let mut c = json!({"id": id, "snippet": {"authorDisplayName": author,
        "authorChannelUrl": format!("http://www.youtube.com/@{author}"),
        "authorChannelId": {"value": format!("UC{author}")}, "textDisplay": text,
        "publishedAt": at(hours_ago)}});
    if let Some(p) = parent {
        c["snippet"]["parentId"] = json!(p);
    }
    c
}

fn thread(
    id: &str,
    author: &str,
    text: &str,
    hours_ago: i64,
    replies: Vec<Value>,
    total: u32,
) -> Value {
    json!({"id": id, "snippet": {"videoId": VIDEO, "totalReplyCount": total,
        "topLevelComment": comment(id, author, text, hours_ago, None)},
        "replies": {"comments": replies}})
}

async fn env(billing: bool) -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    *mock.pages.lock().unwrap() = vec![(
        String::new(),
        json!({"items": [
            thread("UgxTHREAD2", "bob", "second comment", 1, vec![], 0),
            thread("UgxTHREAD1", "ann", "first comment", 3, vec![
                comment("UgxTHREAD1.R1", "cat", "agree with ann", 2, Some("UgxTHREAD1")),
                comment("UgxTHREAD1.R0", "us", "our own reply", 2, Some("UgxTHREAD1"))], 2)]}),
    )];
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    config.billing_enabled = billing;
    let mut y = YouTube::new(Some(("app".into(), "secret".into()))).unwrap();
    y.api_url = base.clone();
    y.token_url = format!("{base}/token");
    config.youtube = y;
    let db = connect(&config).await.expect("database reachable");
    // Rows other runs left on would be read by this test's ticks, through this test's mock.
    db.execute_unprepared(
        "UPDATE youtube_inbox SET enabled = false, units_today = 0, write_units_today = 0; \
         UPDATE social_accounts SET meta = meta || jsonb_build_object('profile_at', now()) \
         WHERE provider = 'youtube'; \
         DELETE FROM youtube_videos; \
         DELETE FROM rate_limit_hits WHERE bucket = 'youtube:inbox:writes'",
    )
    .await
    .unwrap();
    let state = AppState::new(db.clone(), &config);
    let s = TestServer::new(app::bootstrap::front_blocking(state.clone(), &config));
    let email = format!("{}@example.com", Uuid::now_v7());
    let secret = token::new();
    let b = token::new().into_bytes();
    sql::magic_link(&db, &secret, &email, None, 15 * 60).await;
    let res = s
        .post("/auth/magic")
        .add_header("origin", "http://localhost:8080")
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
    let account = Uuid::now_v7();
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, access_token, \
         token_expires_at, meta) VALUES ($1, $2, 'youtube', $3, 'us', $4, now() + interval '2 hours', $5)",
        vec![
            account.into(),
            team.into(),
            CHANNEL.into(),
            state.cipher.encrypt(b"ytok").into(),
            json!({"scope": "https://www.googleapis.com/auth/youtube.force-ssl"}).into(),
        ],
    ))
    .await
    .unwrap();
    Env {
        s,
        db,
        state,
        cookie,
        mock,
        account,
    }
}

impl Env {
    /// Gives the account a channel no other test has, since a grant is kept while another team
    /// has the same channel.
    async fn own_channel(&self) -> String {
        let id = format!("UC{}", Uuid::now_v7().simple());
        *self.mock.channel.lock().unwrap() = id.clone();
        self.sql(&format!(
            "UPDATE social_accounts SET external_id = '{id}' WHERE id = '{}'",
            self.account
        ))
        .await;
        id
    }
    async fn delete(&self, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .delete(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    async fn team(&self) -> String {
        let res = self
            .s
            .get("/v1/team")
            .add_header("cookie", self.cookie.clone())
            .await;
        res.json::<Value>()["id"].as_str().unwrap().to_owned()
    }
    async fn count(&self, sql: &str) -> i64 {
        let stmt = Statement::from_string(DbBackend::Postgres, sql.to_owned());
        let row = self.db.query_one_raw(stmt).await.unwrap().unwrap();
        row.try_get("", "n").unwrap()
    }
    /// The tokens Google was told to end.
    fn revoked(&self) -> Vec<Value> {
        let calls = self.mock.seen("POST", "/revoke");
        calls.into_iter().map(|(_, body)| body).collect()
    }
    /// A video published on the channel with 7 views, last read `read_days` ago: its target.
    async fn counted(&self, read_days: i64, more: &str) -> Uuid {
        let (post, target) = (Uuid::now_v7(), Uuid::now_v7());
        self.sql(&format!(
            "INSERT INTO posts (id, team_id, social_set_id, platform, body, status, published_at, \
             fanned_out) SELECT '{post}', a.team_id, s.id, 'youtube', 'clip', 'published', \
             now() - interval '90 days', true FROM social_accounts a JOIN social_sets s \
             ON s.team_id = a.team_id AND s.is_default WHERE a.id = '{0}'; \
             INSERT INTO post_targets (id, post_id, social_account_id, status, remote_id, \
             published_at) VALUES ('{target}', '{post}', '{0}', 'published', 'v{target}', \
             now() - interval '90 days'); \
             INSERT INTO post_metrics (target_id, post_id, team_id, platform, views, fetched_at) \
             SELECT '{target}', id, team_id, platform, 7, now() - interval '{read_days} days' \
             FROM posts WHERE id = '{post}'; \
             UPDATE post_metrics SET views = 7{more} WHERE target_id = '{target}'",
            self.account
        ))
        .await;
        target
    }
    async fn put(&self, body: Value) -> axum_test::TestResponse {
        let path = format!("/v1/connections/{}/youtube-inbox", self.account);
        self.s
            .put(&path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    async fn get(&self) -> Value {
        let path = format!("/v1/connections/{}/youtube-inbox", self.account);
        self.s
            .get(&path)
            .add_header("cookie", self.cookie.clone())
            .await
            .json()
    }
    async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }
    /// Makes the channel due and runs one tick.
    async fn tick(&self) {
        self.sql(&format!("UPDATE youtube_inbox SET next_poll_at = now() - interval '1 minute' WHERE social_account_id = '{}'", self.account)).await;
        youtube_inbox::tick(&self.state).await.unwrap();
    }
    /// (remote_id, parent, root, automated) of the channel's items, by id.
    async fn items(&self) -> Vec<(String, Option<String>, Option<String>, bool)> {
        let rows = self
            .db
            .query_all_raw(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT remote_id, parent_remote_id, root_remote_id, automated_at IS NOT NULL AS auto \
                         FROM inbox_items WHERE social_account_id = '{}' ORDER BY remote_id", self.account),
            ))
            .await
            .unwrap();
        rows.iter()
            .map(|r| {
                (
                    r.try_get("", "remote_id").unwrap(),
                    r.try_get("", "parent_remote_id").unwrap(),
                    r.try_get("", "root_remote_id").unwrap(),
                    r.try_get("", "auto").unwrap(),
                )
            })
            .collect()
    }
    async fn item(&self, remote: &str) -> Uuid {
        let r = self
            .db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT id FROM inbox_items WHERE social_account_id = '{}' AND remote_id = '{remote}'", self.account),
            ))
            .await
            .unwrap()
            .unwrap();
        r.try_get("", "id").unwrap()
    }
    /// Another person's comment `20` days ago under `video`, as the sweep stores it.
    async fn old_comment(&self, remote: &str, video: &str, answered: bool) {
        self.sql(&format!(
            "INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, remote_id, \
             parent_remote_id, root_remote_id, author_id, text, received_at, replied_at) \
             SELECT '{}', team_id, id, 'youtube', 'comment', '{remote}', '{video}', '{video}', \
             'UCann', 'older', now() - interval '20 days', {} \
             FROM social_accounts WHERE id = '{}'",
            Uuid::now_v7(),
            if answered { "now()" } else { "NULL" },
            self.account
        ))
        .await;
    }
    /// Where the slow pass resumes.
    async fn older_cursor(&self) -> Option<String> {
        let r = self
            .db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                format!(
                    "SELECT older_cursor FROM social_accounts WHERE id = '{}'",
                    self.account
                ),
            ))
            .await
            .unwrap()
            .unwrap();
        r.try_get("", "older_cursor").unwrap()
    }
    /// Makes the slow pass due again (it runs every 6 hours).
    async fn reset_older(&self) {
        self.sql(&format!(
            "UPDATE social_accounts SET older_at = NULL WHERE id = '{}'",
            self.account
        ))
        .await;
    }
    async fn cursor(&self) -> (bool, Option<String>) {
        let r = self
            .db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT newest_at IS NOT NULL AS has, page_token FROM youtube_inbox WHERE social_account_id = '{}'", self.account),
            ))
            .await
            .unwrap()
            .unwrap();
        (
            r.try_get("", "has").unwrap(),
            r.try_get("", "page_token").unwrap(),
        )
    }
}

#[tokio::test]
#[serial]
async fn off_by_default_and_checked_when_set() {
    let e = env(false).await;
    let got = e.get().await;
    assert_eq!(got["enabled"], false);
    assert_eq!(got["poll_minutes"], 30);
    assert_eq!(got["daily_units"], 300);
    assert_eq!(got["idle_units_per_day"], 48);
    // Nothing is read while it is off.
    youtube_inbox::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.count(), 0);
    for (bad, code) in [
        (json!({"poll_minutes": 5}), "invalid_poll"),
        (json!({"poll_minutes": 2000}), "invalid_poll"),
        (json!({"daily_units": 5}), "invalid_budget"),
        (json!({"daily_units": 90000}), "invalid_budget"),
    ] {
        let res = e.put(bad).await;
        assert_eq!(res.status_code(), 422);
        assert_eq!(res.json::<Value>()["error"], code);
    }
    let res = e
        .put(json!({"enabled": true, "poll_minutes": 15, "daily_units": 200}))
        .await;
    assert_eq!(res.status_code(), 200);
    let got = res.json::<Value>();
    assert_eq!(
        (
            got["enabled"].clone(),
            got["poll_minutes"].clone(),
            got["daily_units"].clone()
        ),
        (json!(true), json!(15), json!(200))
    );
    // A channel connected without the comments permission cannot be switched on.
    e.sql(&format!(
        "UPDATE social_accounts SET meta = '{{\"scope\": \"https://www.googleapis.com/auth/youtube.upload\"}}' WHERE id = '{}'",
        e.account
    ))
    .await;
    assert_eq!(e.get().await["reconnect_for_comments"], true);
    let res = e.put(json!({"enabled": true})).await;
    assert_eq!(res.json::<Value>()["error"], "reconnect_for_comments");
    // A reconnect-flagged channel cannot be switched on either.
    let other = env(false).await;
    other
        .sql(&format!(
            "UPDATE social_accounts SET meta = meta || '{{\"reconnect\": true}}' WHERE id = '{}'",
            other.account
        ))
        .await;
    assert_eq!(other.put(json!({"enabled": true})).await.status_code(), 409);
    // Strangers see nothing.
    let stranger = env(false).await;
    let path = format!("/v1/connections/{}/youtube-inbox", e.account);
    let res = stranger
        .s
        .get(&path)
        .add_header("cookie", stranger.cookie.clone())
        .await;
    assert_eq!(res.status_code(), 404);
}

#[tokio::test]
#[serial]
async fn the_first_read_stores_history_as_automated_and_threads_replies() {
    let e = env(false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    let video = Some(VIDEO.to_owned());
    // Top-level comments hang off the video, a reply off its top-level comment; our own reply
    // is not stored. The first read is history: every item is already automated.
    assert_eq!(
        e.items().await,
        vec![
            ("UgxTHREAD1".into(), video.clone(), video.clone(), true),
            (
                "UgxTHREAD1.R1".into(),
                Some("UgxTHREAD1".into()),
                video.clone(),
                true
            ),
            ("UgxTHREAD2".into(), video.clone(), video.clone(), true),
        ]
    );
    // The page, then the video's title (1 unit each).
    assert_eq!(e.mock.seen("GET", "/youtube/v3/commentThreads").len(), 1);
    assert_eq!(e.mock.seen("GET", "/youtube/v3/videos").len(), 1);
    // YouTube sent every reply, so the thread is not read again.
    assert!(e.mock.seen("GET", "/youtube/v3/comments").is_empty());
    let got = e.get().await;
    assert_eq!(got["units_today"], 2);
    assert!(got["last_read_at"].is_string());
    // The item carries the video and what a reply answers.
    let reply = e.item("UgxTHREAD1.R1").await;
    let shown =
        e.s.get(&format!("/v1/inbox-items/{reply}"))
            .add_header("cookie", e.cookie.clone())
            .await
            .json::<Value>();
    assert_eq!(shown["video"]["title"], "My video");
    assert_eq!(
        shown["video"]["thumbnail_url"],
        "https://i.ytimg.com/vi/x/mq.jpg"
    );
    assert_eq!(
        shown["video"]["url"],
        format!("https://www.youtube.com/watch?v={VIDEO}")
    );
    assert_eq!(shown["reply_to"]["text"], "first comment");
    assert_eq!(shown["kind"], "comment");
    assert_eq!(
        shown["remote_url"],
        format!("https://www.youtube.com/watch?v={VIDEO}&lc=UgxTHREAD1.R1")
    );
    // A comment that arrives later is stored (automations run on it, unlike on history);
    // nothing is stored twice.
    e.mock.pages.lock().unwrap()[0].1["items"]
        .as_array_mut()
        .unwrap()
        .insert(0, thread("UgxTHREAD3", "dan", "brand new", 0, vec![], 0));
    e.tick().await;
    let items = e.items().await;
    assert_eq!(items.len(), 4);
    assert!(items.iter().any(|i| i.0 == "UgxTHREAD3"));
    // Not due yet: no call at all.
    let calls = e.mock.count();
    youtube_inbox::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.count(), calls);
}

#[tokio::test]
#[serial]
async fn a_thread_whose_replies_were_cut_or_grew_is_read_again() {
    let e = env(false).await;
    // 3 replies exist, 1 came with the thread.
    *e.mock.pages.lock().unwrap() = vec![(
        String::new(),
        json!({"items": [thread("UgxT9", "ann", "popular", 2, vec![
            comment("UgxT9.A", "bob", "one", 2, Some("UgxT9"))], 3)]}),
    )];
    *e.mock.replies.lock().unwrap() = json!({"items": [
        comment("UgxT9.A", "bob", "one", 2, Some("UgxT9")),
        comment("UgxT9.B", "cat", "two", 1, Some("UgxT9")),
        comment("UgxT9.C", "dan", "three", 1, Some("UgxT9"))]});
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    let reads = e.mock.seen("GET", "/youtube/v3/comments");
    assert_eq!(reads.len(), 1);
    assert!(reads[0].0.contains("parentId=UgxT9"), "{}", reads[0].0);
    assert_eq!(e.items().await.len(), 4);
    // The count is remembered: the same thread is not read again.
    e.tick().await;
    assert_eq!(e.mock.seen("GET", "/youtube/v3/comments").len(), 1);
}

#[tokio::test]
#[serial]
async fn a_reply_to_our_own_reply_lands_under_the_top_level_comment() {
    let e = env(false).await;
    // Our reply came with the thread; YouTube says there is one more, a person answering it.
    *e.mock.pages.lock().unwrap() = vec![(
        String::new(),
        json!({"items": [thread("UgxR1", "ann", "question", 2, vec![
            comment("UgxR1.OURS", "us", "our answer", 2, Some("UgxR1"))], 2)]}),
    )];
    *e.mock.replies.lock().unwrap() = json!({"items": [
        comment("UgxR1.OURS", "us", "our answer", 2, Some("UgxR1")),
        comment("UgxR1.THEIRS", "bob", "and another thing", 1, Some("UgxR1"))]});
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    assert_eq!(e.mock.seen("GET", "/youtube/v3/comments").len(), 1);
    // Both hang off the top-level comment, which is what a reply to a reply is here.
    assert_eq!(
        e.items().await,
        vec![
            ("UgxR1".into(), Some(VIDEO.into()), Some(VIDEO.into()), true),
            (
                "UgxR1.THEIRS".into(),
                Some("UgxR1".into()),
                Some(VIDEO.into()),
                true
            ),
        ]
    );
}

#[tokio::test]
#[serial]
async fn a_used_up_budget_stops_the_poll_until_the_pacific_day_turns() {
    let e = env(false).await;
    e.put(json!({"enabled": true, "daily_units": 20}))
        .await
        .assert_status_ok();
    e.sql(&format!(
        "UPDATE youtube_inbox SET units_today = 20 WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.tick().await;
    assert_eq!(e.mock.count(), 0, "no call is made without room for it");
    let got = e.get().await;
    assert_eq!(got["paused"], "budget");
    assert!(got["message"]
        .as_str()
        .unwrap()
        .contains("midnight Pacific"));
    // Raising the budget lets it go on.
    e.put(json!({"daily_units": 500})).await.assert_status_ok();
    assert_eq!(e.get().await["paused"], Value::Null);
    // A new Pacific day starts it fresh even from a pause.
    e.put(json!({"daily_units": 20})).await.assert_status_ok();
    e.sql(&format!(
        "UPDATE youtube_inbox SET paused_reason = 'budget', period = period - 1 WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    assert_eq!(e.get().await["paused"], Value::Null, "the day turned");
    e.tick().await;
    assert!(e.mock.count() > 0);
    assert_eq!(e.get().await["units_today"], 2);
}

#[tokio::test]
#[serial]
async fn all_channels_together_stop_at_the_shared_budget() {
    let e = env(false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.sql(&format!(
        "UPDATE youtube_inbox SET write_units_today = 4000 WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.tick().await;
    assert_eq!(e.mock.count(), 0);
    assert_eq!(e.get().await["shared_exhausted"], true);
}

#[tokio::test]
#[serial]
async fn quota_and_failures_pause_without_retrying() {
    let e = env(false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.mock.mode.store(1, Ordering::SeqCst);
    e.tick().await;
    assert_eq!(e.mock.count(), 1, "one call, never retried");
    let got = e.get().await;
    assert_eq!(got["paused"], "quota");
    assert!(got["message"].as_str().unwrap().contains("quota"));
    // Paused: not read again, however due.
    e.tick().await;
    assert_eq!(e.mock.count(), 1);
    // Five failed rounds in a row pause it.
    e.put(json!({})).await.assert_status_ok();
    e.sql(&format!(
        "UPDATE youtube_inbox SET paused_reason = NULL WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.mock.mode.store(2, Ordering::SeqCst);
    for _ in 0..5 {
        e.tick().await;
    }
    assert_eq!(e.get().await["paused"], "errors");
    // It reads once more by itself after two hours; failing again, it pauses again at once.
    let calls = e.mock.count();
    let aged = |hours: i32| {
        format!(
            "UPDATE youtube_inbox SET updated_at = now() - interval '{hours} hours' \
             WHERE social_account_id = '{}'",
            e.account
        )
    };
    e.sql(&aged(1)).await;
    e.tick().await;
    assert_eq!(e.mock.count(), calls, "too soon");
    e.sql(&aged(3)).await;
    e.tick().await;
    assert_eq!(e.mock.count(), calls + 1);
    assert_eq!(e.get().await["paused"], "errors");
    // The channel answers again: the pause ends and reading goes on, with no click.
    e.mock.mode.store(0, Ordering::SeqCst);
    e.sql(&aged(3)).await;
    e.tick().await;
    assert_eq!(e.get().await["paused"], Value::Null);
    // A token YouTube refuses flags the account and is not read again.
    let e = env(false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.mock.mode.store(3, Ordering::SeqCst);
    e.tick().await;
    assert_eq!(e.get().await["reconnect"], true);
    assert_eq!(
        e.put(json!({"enabled": true})).await.status_code(),
        200,
        "already on"
    );
}

#[tokio::test]
#[serial]
async fn a_long_sweep_goes_on_at_the_next_tick_and_loses_nothing() {
    let e = env(false).await;
    // 7 pages of one new thread each, all newer than the first read's floor.
    let mut pages = Vec::new();
    for n in 0..7 {
        let token = if n == 0 {
            String::new()
        } else {
            format!("p{n}")
        };
        let mut page =
            json!({"items": [thread(&format!("UgxP{n}"), "ann", "x", n + 1, vec![], 0)]});
        if n < 6 {
            page["nextPageToken"] = json!(format!("p{}", n + 1));
        }
        pages.push((token, page));
    }
    *e.mock.pages.lock().unwrap() = pages;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    // 5 pages a tick; the rest is left where it stopped, to go on a minute later.
    assert_eq!(e.items().await.len(), 5);
    let (has_cursor, page) = e.cursor().await;
    assert!(!has_cursor, "the cursor moves only when a sweep ends");
    assert_eq!(page.as_deref(), Some("p5"));
    // A person's Resume starts a fresh sweep: a token YouTube stopped taking cannot wedge it.
    let res =
        e.s.post(&format!(
            "/v1/connections/{}/youtube-inbox/resume",
            e.account
        ))
        .add_header("origin", WEB)
        .add_header("cookie", e.cookie.clone())
        .json(&json!({}))
        .await;
    res.assert_status_ok();
    assert_eq!(e.cursor().await.1, None);
    e.tick().await;
    assert_eq!(
        e.items().await.len(),
        5,
        "the fresh sweep read the same newest pages again"
    );
    e.tick().await;
    assert_eq!(e.items().await.len(), 7);
    let (has_cursor, page) = e.cursor().await;
    assert!(has_cursor && page.is_none());
}

#[tokio::test]
#[serial]
async fn youtube_data_past_30_days_is_deleted() {
    let e = env(false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    assert_eq!(e.items().await.len(), 3);
    e.sql(&format!(
        "UPDATE inbox_items SET received_at = now() - interval '31 days' WHERE social_account_id = '{}' AND remote_id = 'UgxTHREAD1'",
        e.account
    ))
    .await;
    e.sql("UPDATE youtube_videos SET fetched_at = now() - interval '31 days'")
        .await;
    youtube_inbox::purge(&e.db).await.unwrap();
    assert_eq!(e.items().await.len(), 2);
    let left =
        e.db.query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS n FROM youtube_videos WHERE video_id = 'vid_12345A'".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(left.try_get::<i64>("", "n").unwrap(), 0);
}

impl Env {
    async fn act(&self, item: Uuid, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .post(&format!("/v1/inbox-items/{item}/{path}"))
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    async fn act_on(&self, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .post(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    async fn shown(&self, item: Uuid) -> Value {
        self.s
            .get(&format!("/v1/inbox-items/{item}"))
            .add_header("cookie", self.cookie.clone())
            .await
            .json()
    }
    async fn read_in(&self) {
        self.put(json!({"enabled": true})).await.assert_status_ok();
        self.tick().await;
    }
}

#[tokio::test]
#[serial]
async fn a_reply_goes_under_the_top_level_comment_and_can_be_taken_back() {
    let e = env(false).await;
    e.read_in().await;
    // A reply to a reply goes under the same top-level comment: YouTube replies are one level deep.
    let item = e.item("UgxTHREAD1.R1").await;
    let res = e.act(item, "reply", json!({"text": "thanks!"})).await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let posted = e.mock.seen("POST", "/youtube/v3/comments");
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].1["snippet"]["parentId"], "UgxTHREAD1");
    assert_eq!(posted[0].1["snippet"]["textOriginal"], "thanks!");
    let got = res.json::<Value>();
    assert_eq!(got["replies"][0]["remote_id"], "UgxTHREAD1.OURREPLY");
    assert!(got["replied_at"].is_string());
    assert_eq!(e.get().await["write_units_today"], 50);
    // Only the channel can delete its own reply; owners and admins do.
    let reply_id = got["replies"][0]["id"].as_str().unwrap().to_owned();
    let res = e
        .act(
            item,
            "moderate",
            json!({"action": "delete_reply", "reply_id": reply_id}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let dels = e.mock.seen("DELETE", "/youtube/v3/comments");
    assert_eq!(dels.len(), 1);
    assert!(
        dels[0].0.contains("id=UgxTHREAD1.OURREPLY"),
        "{}",
        dels[0].0
    );
    let got = res.json::<Value>();
    assert_eq!(got["replies"].as_array().unwrap().len(), 0);
    assert_eq!(got["replied_at"], Value::Null, "unanswered again");
    assert_eq!(e.get().await["write_units_today"], 100);
    // A reply that is not this item's is not found, and nothing is called.
    let res = e
        .act(
            item,
            "moderate",
            json!({"action": "delete_reply", "reply_id": Uuid::now_v7()}),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(e.mock.seen("DELETE", "/youtube/v3/comments").len(), 1);
}

#[tokio::test]
#[serial]
async fn comments_can_be_held_published_rejected_and_the_author_banned() {
    let e = env(false).await;
    e.read_in().await;
    let item = e.item("UgxTHREAD2").await;
    let shown = e.shown(item).await;
    assert_eq!(shown["moderation"]["can"], json!(["hold", "reject", "ban"]));
    assert_eq!(shown["moderation"]["hidden"], false);
    assert_eq!(
        e.act(item, "moderate", json!({"action": "hold"}))
            .await
            .status_code(),
        200
    );
    let call = &e
        .mock
        .seen("POST", "/youtube/v3/comments/setModerationStatus")[0];
    assert!(
        call.0.contains("moderationStatus=heldForReview") && call.0.contains("id=UgxTHREAD2"),
        "{}",
        call.0
    );
    let shown = e.shown(item).await;
    assert_eq!(shown["moderation"]["hidden"], true);
    assert_eq!(
        shown["moderation"]["can"],
        json!(["publish", "reject", "ban"])
    );
    e.act(item, "moderate", json!({"action": "publish"}))
        .await
        .assert_status_ok();
    assert_eq!(e.shown(item).await["moderation"]["hidden"], false);
    // Rejecting is for good: the item is done and takes no reply.
    let res = e.act(item, "moderate", json!({"action": "ban"})).await;
    assert_eq!(res.status_code(), 200);
    let calls = e
        .mock
        .seen("POST", "/youtube/v3/comments/setModerationStatus");
    assert!(
        calls[2].0.contains("moderationStatus=rejected") && calls[2].0.contains("banAuthor=true"),
        "{}",
        calls[2].0
    );
    let shown = res.json::<Value>();
    assert_eq!(
        (
            shown["state"].clone(),
            shown["moderation"]["deleted"].clone()
        ),
        (json!("done"), json!(true))
    );
    assert_eq!(shown["moderation"]["can"], json!([]));
    let res = e.act(item, "reply", json!({"text": "hi"})).await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "rejected");
    let res = e.act(item, "moderate", json!({"action": "hold"})).await;
    assert_eq!(res.json::<Value>()["error"], "not_supported");
    // Meta's words are not YouTube's.
    assert_eq!(
        e.act(item, "moderate", json!({"action": "hide"}))
            .await
            .status_code(),
        422
    );
    assert_eq!(e.get().await["write_units_today"], 150);
}

#[tokio::test]
#[serial]
async fn a_refused_write_says_what_to_do() {
    let e = env(false).await;
    e.read_in().await;
    let item = e.item("UgxTHREAD2").await;
    e.mock.mode.store(4, Ordering::SeqCst);
    let res = e.act(item, "reply", json!({"text": "hi"})).await;
    assert_eq!(res.status_code(), 422);
    let got = res.json::<Value>();
    assert_eq!(got["error"], "youtube_failed");
    assert!(
        got["message"]
            .as_str()
            .unwrap()
            .contains("comments are turned off"),
        "{got}"
    );
    let after = e.shown(item).await;
    assert_eq!(after["replies"].as_array().unwrap().len(), 0);
    assert_eq!(
        e.mock.seen("POST", "/youtube/v3/comments").len(),
        1,
        "never retried"
    );
    // A token YouTube refuses says to reconnect.
    e.mock.mode.store(3, Ordering::SeqCst);
    let res = e.act(item, "moderate", json!({"action": "hold"})).await;
    assert_eq!(res.json::<Value>()["error"], "youtube_reconnect_required");
}

#[tokio::test]
#[serial]
async fn a_channel_cannot_spend_more_than_its_write_budget_and_nothing_is_sent_for_a_rejected_thread(
) {
    let e = env(false).await;
    e.read_in().await;
    // Holding a held comment would spend 50 units for nothing: it is refused before YouTube.
    let top = e.item("UgxTHREAD1").await;
    e.act(top, "moderate", json!({"action": "hold"}))
        .await
        .assert_status_ok();
    let again = e.act(top, "moderate", json!({"action": "hold"})).await;
    assert_eq!(again.json::<Value>()["error"], "not_supported");
    assert_eq!(
        e.mock
            .seen("POST", "/youtube/v3/comments/setModerationStatus")
            .len(),
        1
    );
    // A reply under a rejected comment is hidden with it: nothing is sent.
    e.act(top, "moderate", json!({"action": "reject"}))
        .await
        .assert_status_ok();
    let reply = e.item("UgxTHREAD1.R1").await;
    let res = e.act(reply, "reply", json!({"text": "hi"})).await;
    assert_eq!(res.json::<Value>()["error"], "rejected");
    assert!(e.mock.seen("POST", "/youtube/v3/comments").is_empty());
    // Past the day's write budget (40 calls) every write is refused with the reason.
    e.sql(&format!(
        "UPDATE youtube_inbox SET write_units_today = 1980 WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    let other = e.item("UgxTHREAD2").await;
    let res = e.act(other, "reply", json!({"text": "hi"})).await;
    assert_eq!(res.status_code(), 422);
    let got = res.json::<Value>();
    assert_eq!(got["error"], "youtube_write_budget");
    assert!(got["message"]
        .as_str()
        .unwrap()
        .contains("midnight Pacific"));
    assert_eq!(
        e.act(other, "moderate", json!({"action": "reject"}))
            .await
            .status_code(),
        422
    );
}

#[tokio::test]
#[serial]
async fn all_channels_together_cannot_spend_the_quota_uploads_need() {
    let e = env(false).await;
    e.read_in().await;
    let top = e.item("UgxTHREAD1").await;
    // One write short of what all channels may make in a day (4000 units, 50 each).
    e.sql(
        "INSERT INTO rate_limit_hits (bucket) \
         SELECT 'youtube:inbox:writes' FROM generate_series(1, 79)",
    )
    .await;
    // A write the channel's own budget refuses gives its place back.
    let own = |units: i32| {
        format!(
            "UPDATE youtube_inbox SET write_units_today = {units} WHERE social_account_id = '{}'",
            e.account
        )
    };
    e.sql(&own(2000)).await;
    let hold = || e.act(top, "moderate", json!({"action": "hold"}));
    assert_eq!(hold().await.status_code(), 422);
    e.sql(&own(0)).await;
    hold().await.assert_status_ok();
    // The day's places are gone, whatever this channel has left.
    let res = e.act(top, "moderate", json!({"action": "reject"})).await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "youtube_write_budget");
    assert_eq!(
        e.mock
            .seen("POST", "/youtube/v3/comments/setModerationStatus")
            .len(),
        1
    );
}

#[tokio::test]
#[serial]
async fn automations_on_youtube_are_comment_triggers_with_public_replies_only() {
    let e = env(false).await;
    let make = |trigger: &str, actions: Value| {
        json!({"name": "Thanks", "trigger": trigger,
            "conditions": {"account_ids": [e.account]}, "actions": actions})
    };
    let post = |body: Value| e.act_on("/v1/automations", body);
    // Only comments exist on YouTube, and only a public reply can answer one.
    let res = post(make(
        "dm_received",
        json!([{"type": "send_dm", "text": "hi"}]),
    ))
    .await;
    assert_eq!(res.json::<Value>()["error"], "youtube_unsupported_trigger");
    let res = post(make(
        "comment_received",
        json!([{"type": "send_dm", "text": "hi"}]),
    ))
    .await;
    assert_eq!(res.json::<Value>()["error"], "youtube_no_dm");
    let res = post(make(
        "comment_received",
        json!([{"type": "reply_publicly", "text": "Thanks {name}!"}]),
    ))
    .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    // "Test this automation" matches a sample comment and shows the reply it would send.
    let test = json!({"automation": make("comment_received", json!([{"type": "reply_publicly", "text": "Thanks {name}!"}])),
        "sample": {"account_id": e.account, "text": "love it", "author_name": "Ann"}});
    let res = e.act_on("/v1/automations/test", test).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let out = res.json::<Value>();
    assert_eq!(out["matched"], true);
    assert_eq!(out["blocks"], json!([]));
    assert_eq!(out["steps"][0]["status"], "would_send");
    assert_eq!(out["steps"][0]["text"], "Thanks Ann!");
    // A DM in the test is refused with the reason it could never go (the same check as saving).
    let test = json!({"automation": make("comment_received", json!([{"type": "send_dm", "text": "hi"}])),
        "sample": {"account_id": e.account, "text": "love it"}});
    let res = e.act_on("/v1/automations/test", test).await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "youtube_no_dm");
    // A new comment is answered once, in public, under its top-level comment.
    e.read_in().await;
    e.mock.pages.lock().unwrap()[0].1["items"]
        .as_array_mut()
        .unwrap()
        .insert(0, thread("UgxTHREAD9", "dan", "brand new", 0, vec![], 0));
    e.tick().await;
    // The reply is written and held: nothing reaches YouTube until a person sends it.
    assert!(e.mock.seen("POST", "/youtube/v3/comments").is_empty());
    let item = e.item("UgxTHREAD9").await;
    let shown =
        e.s.get(&format!("/v1/inbox-items/{item}"))
            .add_header("cookie", e.cookie.clone())
            .await
            .json::<Value>();
    assert_eq!(shown["ai_draft"], "Thanks dan!", "{shown}");
    let res = e.act(item, "reply", json!({"text": "Thanks dan!"})).await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let sent = e.mock.seen("POST", "/youtube/v3/comments");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["snippet"]["parentId"], "UgxTHREAD9");
}

#[tokio::test]
#[serial]
async fn an_api_token_sees_nothing_of_youtube_in_the_inbox() {
    let e = env(false).await;
    e.read_in().await;
    let item = e.item("UgxTHREAD1").await;
    let res = e
        .act_on(
            "/v1/api-tokens",
            json!({"name": "assistant", "inbox": true}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let secret = res.json::<Value>()["secret"].as_str().unwrap().to_owned();
    let auth = format!("Bearer {secret}");
    let res =
        e.s.get(&format!("/v1/inbox-items/{item}"))
            .add_header("authorization", auth.clone())
            .await;
    assert_eq!(res.status_code(), 404, "{}", res.text());
    let res =
        e.s.post(&format!("/v1/inbox-items/{item}/reply"))
            .add_header("authorization", auth)
            .json(&json!({"text": "hi"}))
            .await;
    assert_eq!(res.status_code(), 404, "{}", res.text());
    assert!(e.mock.seen("POST", "/youtube/v3/comments").is_empty());
    // A comment a member kept as a testimonial is still YouTube's: the token gets none of it.
    let res = e
        .act_on("/v1/testimonials", json!({"inbox_item_id": item}))
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let kept = res.json::<Value>()["id"].as_str().unwrap().to_owned();
    let auth = format!("Bearer {secret}");
    let list =
        e.s.get("/v1/testimonials")
            .add_header("authorization", auth.clone())
            .await;
    list.assert_status_ok();
    assert_eq!(list.json::<Value>()["items"], json!([]));
    let res =
        e.s.patch(&format!("/v1/testimonials/{kept}"))
            .add_header("authorization", auth.clone())
            .json(&json!({"note": "n"}))
            .await;
    assert_eq!(res.status_code(), 404, "{}", res.text());
    let other = e.item("UgxTHREAD2").await;
    let res =
        e.s.post("/v1/testimonials")
            .add_header("authorization", auth)
            .json(&json!({"inbox_item_id": other}))
            .await;
    assert_eq!(res.status_code(), 404, "{}", res.text());
}

#[tokio::test]
#[serial]
async fn a_dm_step_of_an_unscoped_automation_is_skipped_on_youtube_and_nothing_is_sent() {
    let e = env(false).await;
    // No account list: it is saved, and a YouTube comment meets a DM it can never send.
    let body = json!({"name": "Welcome", "trigger": "comment_received",
        "actions": [{"type": "send_dm", "text": "hi"}]});
    let res = e.act_on("/v1/automations", body).await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let id = res.json::<Value>()["id"].as_str().unwrap().to_owned();
    e.read_in().await;
    e.mock.pages.lock().unwrap()[0].1["items"]
        .as_array_mut()
        .unwrap()
        .insert(0, thread("UgxTHREAD8", "eve", "fresh", 0, vec![], 0));
    e.tick().await;
    assert!(e.mock.seen("POST", "/youtube/v3/comments").is_empty());
    let runs =
        e.s.get(&format!("/v1/automations/{id}/runs"))
            .add_header("cookie", e.cookie.clone())
            .await
            .json::<Value>();
    let run = &runs["runs"][0];
    assert_eq!(
        (run["status"].clone(), run["reason"].clone()),
        (json!("skipped"), json!("youtube_no_dm")),
        "{runs}"
    );
}

#[tokio::test]
#[serial]
async fn the_slow_pass_reads_older_videos_where_the_channel_replied() {
    let e = env(false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    // Six videos from 20 days ago, each still holding an unanswered comment; the mock answers
    // each with the channel's own reply under that comment.
    for n in 0..6 {
        let video = format!("old_{n}");
        let top = format!("{video}.T");
        e.old_comment(&top, &video, false).await;
        let mut page = json!({"items": [thread(&top, "ann", "older comment", 480, vec![
            comment(&format!("{top}.R"), "us", "answered", 470, Some(&top))], 1)]});
        page["items"][0]["snippet"]["videoId"] = json!(video);
        e.mock.videos.lock().unwrap().insert(video, page);
    }
    // One whose only comment is answered here already: never read.
    e.old_comment("old_9.T", "old_9", true).await;
    e.mock
        .videos
        .lock()
        .unwrap()
        .insert("old_9".into(), json!({"items": []}));

    let asked = |video: &str| {
        e.mock
            .seen("GET", "/youtube/v3/commentThreads")
            .iter()
            .filter(|(q, _)| q.contains(&format!("videoId={video}")))
            .count()
    };

    e.tick().await;
    for n in 0..5 {
        assert_eq!(asked(&format!("old_{n}")), 1, "old_{n}");
    }
    // Five a round: the sixth waits, and the answered one is never read.
    assert_eq!(asked("old_5"), 0);
    assert_eq!(asked("old_9"), 0);
    // The channel's own reply there answers the comment it is under, as history.
    let row =
        e.db.query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "SELECT replied_at IS NOT NULL AS ok, automated_at IS NOT NULL AS auto \
                 FROM inbox_items WHERE social_account_id = '{}' AND remote_id = 'old_0.T'",
                e.account
            ),
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(row.try_get::<bool>("", "ok").unwrap());
    // The cursor says where the round stopped.
    assert_eq!(e.older_cursor().await, Some("old_4".to_owned()));
    // Not due again for 6 hours.
    e.tick().await;
    assert_eq!(asked("old_5"), 0);
    // The next round resumes at the sixth, then starts over after it.
    e.reset_older().await;
    e.tick().await;
    assert_eq!(asked("old_5"), 1);
    assert_eq!(asked("old_9"), 0);
    assert_eq!(e.older_cursor().await, None);
}

/// A comment over a day old when it is first read (a gap read in more than one go) is history: no
/// automation answers it, while one written just now is left to them.
#[tokio::test]
#[serial]
async fn a_comment_over_a_day_old_is_history_on_any_read() {
    let e = env(false).await;
    e.read_in().await;
    {
        let mut pages = e.mock.pages.lock().unwrap();
        let items = pages[0].1["items"].as_array_mut().unwrap();
        items.insert(0, thread("UgxNEW", "dan", "brand new", 0, vec![], 0));
        items.push(thread("UgxOLD", "eve", "a while ago", 30, vec![], 0));
    }
    e.tick().await;
    // Stored as automated in the same statement, or marked by the run that came after.
    for (id, history) in [("UgxNEW", false), ("UgxOLD", true)] {
        let row =
            e.db.query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                format!(
                    "SELECT automated_at = created_at AS history FROM inbox_items \
                     WHERE social_account_id = '{}' AND remote_id = '{id}'",
                    e.account
                ),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<bool>("", "history").unwrap(), history, "{id}");
    }
}

#[tokio::test]
#[serial]
async fn a_disconnect_ends_the_grant_and_deletes_what_was_read() {
    let e = env(false).await;
    let channel = e.own_channel().await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    assert!(!e.items().await.is_empty());
    let target = e.counted(1, "").await;
    // The refresh token is the grant; the access token alone would only end with the hour.
    let sealed = URL_SAFE_NO_PAD.encode(e.state.cipher.encrypt(b"yrefresh"));
    e.sql(&format!(
        "UPDATE social_accounts SET meta = meta || '{{\"refresh_token\": \"{sealed}\"}}' \
         WHERE id = '{}'",
        e.account
    ))
    .await;
    let team = e.team().await;
    let path = format!("/v1/connections/{}", e.account);
    assert_eq!(e.delete(&path, json!({})).await.status_code(), 204);

    assert_eq!(e.revoked(), [json!("token=yrefresh")]);
    assert!(e.items().await.is_empty());
    let numbers = format!("SELECT count(*) AS n FROM post_metrics WHERE target_id = '{target}'");
    assert_eq!(e.count(&numbers).await, 0);
    let kept = format!(
        "SELECT count(*) AS n FROM account_archives WHERE team_id = '{team}' \
         AND external_id = '{channel}'"
    );
    assert_eq!(e.count(&kept).await, 0, "no history is kept");
}

#[tokio::test]
#[serial]
async fn a_channel_another_team_still_has_keeps_its_grant() {
    let e = env(false).await;
    let channel = e.own_channel().await;
    let other = env(false).await;
    other
        .sql(&format!(
            "UPDATE social_accounts SET external_id = '{channel}' WHERE id = '{}'",
            other.account
        ))
        .await;
    let path = format!("/v1/connections/{}", e.account);
    assert_eq!(e.delete(&path, json!({})).await.status_code(), 204);
    assert!(e.revoked().is_empty());
    // The last one ends it.
    let path = format!("/v1/connections/{}", other.account);
    assert_eq!(other.delete(&path, json!({})).await.status_code(), 204);
    assert_eq!(other.revoked(), [json!("token=ytok")]);
}

#[tokio::test]
#[serial]
async fn a_grant_google_does_not_end_never_stops_the_disconnect() {
    for (token, mode) in [("dead", 0), ("ytok", 3)] {
        let e = env(false).await;
        e.own_channel().await;
        let sealed = URL_SAFE_NO_PAD.encode(e.state.cipher.encrypt(token.as_bytes()));
        e.sql(&format!(
            "UPDATE social_accounts SET meta = meta || '{{\"refresh_token\": \"{sealed}\"}}' \
             WHERE id = '{}'",
            e.account
        ))
        .await;
        e.mock.mode.store(mode, Ordering::SeqCst);
        let path = format!("/v1/connections/{}", e.account);
        assert_eq!(e.delete(&path, json!({})).await.status_code(), 204);
        assert_eq!(e.revoked().len(), 1);
    }
}

#[tokio::test]
#[serial]
async fn deleting_the_team_or_the_account_ends_its_grants() {
    // The whole account, with the one team only its owner is in.
    let e = env(false).await;
    e.own_channel().await;
    let me =
        e.s.get("/auth/me")
            .add_header("cookie", e.cookie.clone())
            .await
            .json::<Value>();
    let res = e.delete("/v1/account", json!({"email": me["email"]})).await;
    assert_eq!(res.status_code(), 204, "{}", res.text());
    assert_eq!(e.revoked(), [json!("token=ytok")]);

    // One team of two.
    let e = env(false).await;
    e.own_channel().await;
    let res =
        e.s.post("/v1/teams")
            .add_header("origin", WEB)
            .add_header("cookie", e.cookie.clone())
            .json(&json!({"name": "Second"}))
            .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let team = e.team().await;
    e.sql(&format!(
        "UPDATE social_accounts SET team_id = '{team}' WHERE id = '{}'",
        e.account
    ))
    .await;
    let res = e.delete("/v1/team", json!({"team": team})).await;
    assert_eq!(res.status_code(), 204, "{}", res.text());
    assert_eq!(e.revoked(), [json!("token=ytok")]);
}

#[tokio::test]
#[serial]
async fn numbers_not_confirmed_for_30_days_are_emptied() {
    let e = env(false).await;
    let fresh = e.counted(29, "").await;
    let old = e.counted(31, "").await;
    let gone = e.counted(1, ", error = 'gone', attempts = 4").await;
    let looking = e.counted(1, ", error = 'gone', attempts = 1").await;
    let failing = e.counted(1, ", error = 'denied', attempts = 30").await;
    youtube_inbox::purge(&e.db).await.unwrap();
    for (target, left) in [(fresh, 1), (old, 0), (gone, 0), (looking, 1), (failing, 0)] {
        let sql =
            format!("SELECT count(views) AS n FROM post_metrics WHERE target_id = '{target}'");
        assert_eq!(e.count(&sql).await, left);
        // The row stays, so a channel connected again is read again.
        let sql = format!("SELECT count(*) AS n FROM post_metrics WHERE target_id = '{target}'");
        assert_eq!(e.count(&sql).await, 1);
    }
}

#[tokio::test]
#[serial]
async fn a_channels_name_is_read_again_and_goes_when_its_access_ended() {
    let e = env(false).await;
    e.own_channel().await;
    let named = |name: &str| {
        format!(
            "SELECT count(*) AS n FROM social_accounts WHERE id = '{}' AND display_name = '{name}'",
            e.account
        )
    };
    let read = || e.mock.seen("GET", "/youtube/v3/channels").len();
    let age = |days: i64| {
        format!(
            "UPDATE social_accounts SET meta = meta || jsonb_build_object('profile_at', \
             now() - interval '{days} days') WHERE id = '{}'",
            e.account
        )
    };
    youtube_inbox::profiles(&e.state).await.unwrap();
    assert_eq!(read(), 0, "just connected");
    e.sql(&age(26)).await;
    youtube_inbox::profiles(&e.state).await.unwrap();
    youtube_inbox::profiles(&e.state).await.unwrap();
    assert_eq!(read(), 1);
    assert_eq!(e.count(&named("New name")).await, 1);

    // The access was taken away at Google: found by the next read, and the name goes at 30 days.
    e.mock.mode.store(3, Ordering::SeqCst);
    e.sql(&age(26)).await;
    youtube_inbox::profiles(&e.state).await.unwrap();
    let flagged = format!(
        "SELECT count(*) AS n FROM social_accounts WHERE id = '{}' AND meta->>'reconnect' = 'true'",
        e.account
    );
    assert_eq!(e.count(&flagged).await, 1);
    youtube_inbox::purge(&e.db).await.unwrap();
    assert_eq!(e.count(&named("New name")).await, 1);
    e.sql(&age(31)).await;
    youtube_inbox::purge(&e.db).await.unwrap();
    assert_eq!(e.count(&named("YouTube channel")).await, 1);
    let bare = format!(
        "SELECT count(*) AS n FROM social_accounts WHERE id = '{}' AND handle IS NULL \
         AND avatar_url IS NULL",
        e.account
    );
    assert_eq!(e.count(&bare).await, 1);
}

/// Taken for "no channel" it would flag the account, and a person would have to connect it again.
#[tokio::test]
#[serial]
async fn a_name_read_that_breaks_off_flags_no_reconnect_and_is_read_again() {
    let e = env(false).await;
    e.own_channel().await;
    e.sql(&format!(
        "UPDATE social_accounts SET meta = meta || jsonb_build_object('profile_at', \
         now() - interval '26 days') WHERE id = '{}'",
        e.account
    ))
    .await;
    let now = |what: &str| {
        format!(
            "SELECT count(*) AS n FROM social_accounts WHERE id = '{}' AND {what}",
            e.account
        )
    };
    *e.mock.cut.lock().unwrap() = Some(|path, _| path == "/youtube/v3/channels");
    youtube_inbox::profiles(&e.state).await.unwrap();
    assert_eq!(e.count(&now("meta->>'reconnect' = 'true'")).await, 0);
    assert_eq!(e.count(&now("display_name = 'New name'")).await, 0);
    *e.mock.cut.lock().unwrap() = None;
    youtube_inbox::profiles(&e.state).await.unwrap();
    assert_eq!(e.count(&now("display_name = 'New name'")).await, 1);
    assert_eq!(e.mock.seen("GET", "/youtube/v3/channels").len(), 2);
}

/// A channel that does not answer holds up its own name, not the comments of every channel.
#[tokio::test]
#[serial]
async fn a_hanging_name_read_holds_up_no_round_and_runs_once() {
    let e = env(false).await;
    e.own_channel().await;
    e.sql(&format!(
        "UPDATE social_accounts SET meta = meta || jsonb_build_object('profile_at', \
         now() - interval '26 days') WHERE id = '{0}'; \
         INSERT INTO youtube_inbox (social_account_id, enabled, next_poll_at) \
         VALUES ('{0}', true, now())",
        e.account
    ))
    .await;
    let named = || e.mock.seen("GET", "/youtube/v3/channels").len();
    e.mock.mode.store(5, Ordering::SeqCst);
    let first = youtube_inbox::start_profiles(&e.state);
    for _ in 0..500 {
        if named() == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // The next hour comes while the first still waits.
    youtube_inbox::start_profiles(&e.state).await.unwrap();
    let round = youtube_inbox::tick(&e.state);
    let round = tokio::time::timeout(std::time::Duration::from_secs(10), round).await;
    let comments = e.mock.seen("GET", "/youtube/v3/commentThreads").len();
    let asked = named();
    e.mock.mode.store(0, Ordering::SeqCst);
    first.await.unwrap();
    round.expect("the round waited for the name").unwrap();
    assert_eq!((asked, named()), (1, 1));
    assert!(comments > 0);
    let sql = format!(
        "SELECT count(*) AS n FROM social_accounts WHERE id = '{}' AND display_name = 'New name'",
        e.account
    );
    assert_eq!(e.count(&sql).await, 1);
}

#[tokio::test]
#[serial]
async fn a_first_read_whose_page_breaks_off_goes_on_from_that_page() {
    let e = env(false).await;
    *e.mock.pages.lock().unwrap() = (0..3)
        .map(|n| {
            let token = if n == 0 { "".into() } else { format!("p{n}") };
            let new = thread(&format!("UgxP{n}"), "ann", "x", n + 1, vec![], 0);
            let mut page = json!({"items": [new]});
            if n < 2 {
                page["nextPageToken"] = json!(format!("p{}", n + 1));
            }
            (token, page)
        })
        .collect();
    e.put(json!({"enabled": true})).await.assert_status_ok();
    *e.mock.cut.lock().unwrap() = Some(|_, query| query.contains("pageToken=p1"));
    e.tick().await;
    assert_eq!(e.items().await.len(), 1);
    assert_eq!(e.cursor().await, (false, Some("p1".to_owned())));
    *e.mock.cut.lock().unwrap() = None;
    e.tick().await;
    assert_eq!(e.items().await.len(), 3);
    assert_eq!(e.cursor().await, (true, None));
}

/// Taken for "no replies" they would count as read and never be asked for again.
#[tokio::test]
#[serial]
async fn replies_that_break_off_are_read_again() {
    let e = env(false).await;
    let new = thread("UgxT", "ann", "x", 1, vec![], 1);
    *e.mock.pages.lock().unwrap() = vec![(String::new(), json!({"items": [new]}))];
    *e.mock.replies.lock().unwrap() =
        json!({"items": [comment("UgxT.R1", "bob", "me too", 1, Some("UgxT"))]});
    e.put(json!({"enabled": true})).await.assert_status_ok();
    *e.mock.cut.lock().unwrap() = Some(|path, _| path == "/youtube/v3/comments");
    e.tick().await;
    assert_eq!(e.items().await.len(), 1);
    *e.mock.cut.lock().unwrap() = None;
    e.tick().await;
    assert_eq!(e.items().await.len(), 2);
}
