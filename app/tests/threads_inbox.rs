//! The Threads inbox against a mock Threads (no real Threads call): what the poll stores and
//! skips, the first read and old items never being answered, replying, hiding, the errors and
//! the webhook hint. Needs `DATABASE_URL` like the request tests.
#[path = "support/cut.rs"]
mod cut;
#[path = "support/sql.rs"]
mod sql;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex,
    },
    time::Duration as Wait,
};

use app::{config::Config, connect, state::AppState};

use app::services::connectors::threads::Threads;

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
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:3000";

/// 0 works, 1 every read answers a dead token (190), 2 the replies are refused for a missing
/// permission (10), 3 every call is rate limited, 4 the mentions are refused (10), 5 a
/// reply is refused for a dead token, 7 the publish step fails with an unknown error (the reply
/// may be up), 8 the publish step is rate limited (nothing was posted).
#[derive(Default)]
struct Mock {
    mode: AtomicU8,
    /// (method, path, query, body)
    calls: Mutex<Vec<(String, String, String, String)>>,
    posts: Mutex<Value>,
    mentions: Mutex<Value>,
    /// Paths that end in this get half an answer.
    cut: Mutex<Option<&'static str>>,
    /// By post id: the conversation under it, and the post itself for `GET /{id}`.
    conversations: Mutex<HashMap<String, Value>>,
    nodes: Mutex<HashMap<String, Value>>,
}

impl Mock {
    fn seen(&self, method: &str, path: &str) -> Vec<(String, String)> {
        let calls = self.calls.lock().unwrap();
        let hit = calls.iter().filter(|c| c.0 == method && c.1 == path);
        hit.map(|c| (c.2.clone(), c.3.clone())).collect()
    }
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

fn refusal(code: i64, message: &str) -> Response {
    let body = json!({"error": {"message": message, "type": "OAuthException", "code": code}});
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

async fn handler(State(m): State<Arc<Mock>>, method: Method, uri: Uri, body: Bytes) -> Response {
    let (path, query) = (
        uri.path().to_owned(),
        uri.query().unwrap_or_default().to_owned(),
    );
    let sent = String::from_utf8_lossy(&body).into_owned();
    m.calls
        .lock()
        .unwrap()
        .push((method.to_string(), path.clone(), query.clone(), sent));
    if m.cut.lock().unwrap().is_some_and(|end| path.ends_with(end)) {
        return cut::cut();
    }
    let mode = m.mode.load(Ordering::SeqCst);
    let publishing = path.ends_with("/threads") && method == Method::POST;
    match mode {
        1 if method == Method::GET => return refusal(190, "Error validating access token"),
        3 => return StatusCode::TOO_MANY_REQUESTS.into_response(),
        5 if publishing => return refusal(190, "Error validating access token"),
        7 if path.ends_with("/threads_publish") => {
            return refusal(1, "An unknown error has occurred")
        }
        8 if path.ends_with("/threads_publish") => {
            return StatusCode::TOO_MANY_REQUESTS.into_response()
        }
        2 if path.ends_with("/conversation") || path.ends_with("/replies") => {
            return refusal(10, "Application does not have permission for this action")
        }
        4 if path.ends_with("/mentions") => return refusal(10, "No permission"),
        6 if path.ends_with("/conversation") => return refusal(10, "Not allowed for this post"),
        _ => {}
    }
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method.as_str(), segments.as_slice()) {
        ("GET", ["v1.0", "1", "threads"]) => Json(m.posts.lock().unwrap().clone()).into_response(),
        ("GET", ["v1.0", "1", "replies"]) => Json(json!({"data": []})).into_response(),
        ("GET", ["v1.0", "1", "mentions"]) => {
            Json(m.mentions.lock().unwrap().clone()).into_response()
        }
        ("GET", ["v1.0", id, "conversation"]) => {
            let found = m.conversations.lock().unwrap().get(*id).cloned();
            Json(found.unwrap_or(json!({"data": []}))).into_response()
        }
        ("POST", ["v1.0", "1", "threads"]) => Json(json!({"id": "C1"})).into_response(),
        ("POST", ["v1.0", "1", "threads_publish"]) => Json(json!({"id": "R1"})).into_response(),
        ("POST", ["v1.0", _, "manage_reply"]) => Json(json!({"success": true})).into_response(),
        ("GET", ["v1.0", _]) if query.contains("status") => {
            Json(json!({"status": "FINISHED"})).into_response()
        }
        ("GET", ["v1.0", id]) => {
            let found = m.nodes.lock().unwrap().get(*id).cloned();
            match found {
                Some(n) => Json(n).into_response(),
                None if *id == "R1" => {
                    Json(json!({"permalink": "https://www.threads.com/@us/post/R1"}))
                        .into_response()
                }
                None => refusal(100, "Unsupported get request"),
            }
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
    team: Uuid,
}

/// A time as Threads writes it, `minutes` ago.
fn ago(minutes: i64) -> String {
    (Utc::now() - Duration::minutes(minutes))
        .format("%Y-%m-%dT%H:%M:%S+0000")
        .to_string()
}

fn reply(id: &str, user: &str, to: &str, minutes: i64) -> Value {
    json!({"id": id, "text": format!("reply {id}"), "username": user, "timestamp": ago(minutes),
        "media_type": "TEXT_POST", "is_reply": true, "is_reply_owned_by_me": user == "us",
        "has_replies": false, "replied_to": {"id": to}, "root_post": {"id": "100"},
        "permalink": format!("https://www.threads.com/@{user}/post/{id}")})
}

async fn env() -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    *mock.posts.lock().unwrap() = json!({"data": [
        {"id": "100", "timestamp": ago(60 * 24), "has_replies": true},
        {"id": "101", "timestamp": ago(60 * 24), "has_replies": false}]});
    // Under our post 100: ann and a person ann answered (not for us), our own reply 201, and bob
    // under it; a mention by dee, and a mention that is also a reply (ann's).
    mock.conversations.lock().unwrap().insert(
        "100".into(),
        json!({"data": [
            reply("203", "bob", "201", 50),
            reply("202", "cat", "200", 55),
            reply("201", "us", "100", 58),
            reply("200", "ann", "100", 59)]}),
    );
    *mock.mentions.lock().unwrap() = json!({"data": [
        {"id": "300", "text": "hey @us", "username": "dee", "timestamp": ago(40),
         "media_type": "TEXT_POST", "is_reply": false, "has_replies": false,
         "permalink": "https://www.threads.com/@dee/post/300"},
        reply("200", "ann", "100", 59)]});
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    let mut t = Threads::new(Some(("app".into(), "secret".into()))).unwrap();
    t.graph_url = base;
    t.publish_wait = Wait::from_millis(1);
    t.poll_every = Wait::from_millis(1);
    t.webhook_token = Some("hook".into());
    config.threads = t;
    let db = connect(&config).await.expect("database reachable");
    // Rows other runs left would be read by this test's ticks, through this test's mock.
    db.execute_unprepared(
        "UPDATE social_accounts SET meta = meta || '{\"reconnect\": true}' WHERE provider = 'threads'",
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
         token_expires_at, meta, created_at) VALUES ($1, $2, 'threads', '1', 'us', $3, \
         now() + interval '40 days', '{}', now() - interval '30 days')",
        vec![
            account.into(),
            team.into(),
            state.cipher.encrypt(b"ttok").into(),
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
        team,
    }
}

impl Env {
    async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }
    /// Makes the account due (`full`: for the whole window too) and runs one tick.
    async fn tick(&self, full: bool) {
        let full = if full {
            "interval '2 hours'"
        } else {
            "interval '1 minute'"
        };
        self.sql(&format!(
            "UPDATE social_accounts SET threads_synced_at = now() - interval '10 minutes', \
             threads_full_at = now() - {full} WHERE id = '{}' AND threads_synced_at IS NOT NULL",
            self.account
        ))
        .await;
        threads_inbox::tick(&self.state).await.unwrap();
    }
    /// Waits for the automations a tick started in the background to end (every item of the
    /// account has `automated_at`).
    async fn settled(&self) {
        for _ in 0..100 {
            let sql = format!(
                "SELECT count(*) AS n FROM inbox_items WHERE social_account_id = '{}' \
                 AND automated_at IS NULL",
                self.account
            );
            let r = self
                .db
                .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
                .await
                .unwrap()
                .unwrap();
            if r.try_get::<i64>("", "n").unwrap() == 0 {
                return;
            }
            tokio::time::sleep(Wait::from_millis(50)).await;
        }
        panic!("automations did not finish");
    }
    /// (kind, remote_id, parent, automated) of the account's items.
    async fn items(&self) -> Vec<(String, String, Option<String>, bool)> {
        let sql = format!(
            "SELECT kind, remote_id, parent_remote_id, automated_at IS NOT NULL AS auto \
             FROM inbox_items WHERE social_account_id = '{}' ORDER BY remote_id",
            self.account
        );
        let rows = self
            .db
            .query_all_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap();
        rows.iter()
            .map(|r| {
                (
                    r.try_get("", "kind").unwrap(),
                    r.try_get("", "remote_id").unwrap(),
                    r.try_get("", "parent_remote_id").unwrap(),
                    r.try_get("", "auto").unwrap(),
                )
            })
            .collect()
    }
    async fn item(&self, remote: &str) -> Uuid {
        let sql = format!(
            "SELECT id FROM inbox_items WHERE social_account_id = '{}' AND remote_id = '{remote}'",
            self.account
        );
        let r = self
            .db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap();
        r.try_get("", "id").unwrap()
    }
    async fn meta(&self) -> Value {
        let sql = format!(
            "SELECT meta FROM social_accounts WHERE id = '{}'",
            self.account
        );
        let r = self
            .db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap();
        r.try_get("", "meta").unwrap()
    }
    /// Another person's reply `days` days ago under `root`, as a pass stores it.
    async fn old_reply(&self, remote: &str, root: &str, days: i64, answered: bool) {
        self.sql(&format!(
            "INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, remote_id, \
             parent_remote_id, root_remote_id, author_id, author_handle, text, received_at, \
             replied_at) VALUES ('{}', '{}', '{}', 'threads', 'comment', '{remote}', '{root}', \
             '{root}', 'ann', 'ann', 'older', now() - interval '{days} days', {})",
            Uuid::now_v7(),
            self.team,
            self.account,
            if answered { "now()" } else { "NULL" }
        ))
        .await;
    }
    /// Whether the item `remote` holds the account's answer.
    async fn replied(&self, remote: &str) -> bool {
        let r = self
            .db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                format!(
                    "SELECT replied_at IS NOT NULL AS ok FROM inbox_items \
                     WHERE social_account_id = '{}' AND remote_id = '{remote}'",
                    self.account
                ),
            ))
            .await
            .unwrap()
            .unwrap();
        r.try_get("", "ok").unwrap()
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
    async fn get(&self, path: &str) -> axum_test::TestResponse {
        self.s
            .get(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .await
    }

    /// A queued reply's end: the job once it is `sent`, `failed` or `unsure`.
    async fn ended(&self, job: &str) -> Value {
        for _ in 0..200 {
            let got = self
                .get(&format!("/v1/reply-jobs/{job}"))
                .await
                .json::<Value>();
            if !matches!(got["state"].as_str(), Some("queued" | "sending")) {
                return got;
            }
            tokio::time::sleep(Wait::from_millis(50)).await;
        }
        panic!("the reply job never ended");
    }

    async fn post(&self, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .post(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
}

fn kinds(items: &[(String, String, Option<String>, bool)]) -> Vec<(&str, &str)> {
    items.iter().map(|i| (i.0.as_str(), i.1.as_str())).collect()
}

#[tokio::test]
#[serial]
async fn the_first_read_stores_replies_and_mentions_as_already_automated() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    // Directly under our post (ann 200) or under our own reply (bob 203) are for us; cat answers
    // ann, our own reply 201 is skipped; dee's mention is one; ann's reply is not a mention twice.
    assert_eq!(
        kinds(&e.items().await),
        [("comment", "200"), ("comment", "203"), ("mention", "300")]
    );
    let items = e.items().await;
    assert!(items.iter().all(|i| i.3), "the first read answers nothing");
    assert_eq!(items[1].2.as_deref(), Some("201"));
    // The account was probed for the permission and the posts without replies were not read.
    assert_eq!(e.mock.seen("GET", "/v1.0/1/replies").len(), 1);
    assert_eq!(e.mock.seen("GET", "/v1.0/100/conversation").len(), 1);
    assert_eq!(e.mock.seen("GET", "/v1.0/101/conversation").len(), 0);
    // Nothing is due for 5 minutes.
    let calls = e.mock.count();
    threads_inbox::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.count(), calls);
    // The contact is the username, and the item says what it holds.
    let sql = format!(
        "SELECT author_id, author_handle, text, permalink FROM inbox_items WHERE social_account_id = '{}' AND remote_id = '200'",
        e.account
    );
    let r =
        e.db.query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(r.try_get::<String>("", "author_id").unwrap(), "ann");
    assert_eq!(r.try_get::<String>("", "text").unwrap(), "reply 200");
    assert_eq!(
        r.try_get::<String>("", "permalink").unwrap(),
        "https://www.threads.com/@ann/post/200"
    );
}

#[tokio::test]
#[serial]
async fn a_later_pass_adds_only_what_is_new_and_leaves_old_items_unanswered() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    // A fresh reply, and one from 3 days ago a full pass finds late (a gap in the polling).
    {
        let mut c = e.mock.conversations.lock().unwrap();
        let all = c.get_mut("100").unwrap();
        let list = all["data"].as_array_mut().unwrap();
        list.insert(0, reply("204", "eve", "100", 1));
        list.push(reply("199", "fay", "100", 60 * 24 * 3));
    }
    e.tick(false).await;
    e.settled().await;
    // The fast pass keeps to the last 2 days of posts but takes what the conversation holds.
    let items = e.items().await;
    let fresh = items.iter().find(|i| i.1 == "204").unwrap();
    assert_eq!(
        items.iter().filter(|i| i.1 == "200").count(),
        1,
        "no duplicates"
    );
    let old = items.iter().find(|i| i.1 == "199").unwrap();
    assert!(old.3, "a reply older than a day is stored as automated");
    // A reply that came since is run through automations right away: no run row is needed to
    // see it was not left for the sweep, so it has `automated_at` once the tick ended.
    assert!(fresh.3, "automations ran over it (none matched)");
    // The fast pass makes no permission probe.
    assert_eq!(e.mock.seen("GET", "/v1.0/1/replies").len(), 1);
    // A reply to our own reply, which only the hourly gap pass finds.
    {
        let mut c = e.mock.conversations.lock().unwrap();
        let all = c.get_mut("100").unwrap();
        all["data"]
            .as_array_mut()
            .unwrap()
            .insert(0, reply("206", "hal", "201", 1));
    }
    e.tick(true).await;
    assert_eq!(
        e.mock.seen("GET", "/v1.0/1/replies").len(),
        2,
        "the hourly pass probes"
    );
    let items = e.items().await;
    let nested = items.iter().find(|i| i.1 == "206").unwrap();
    assert_eq!(nested.2.as_deref(), Some("201"), "under our reply");
}

#[tokio::test]
#[serial]
async fn an_automation_answers_a_new_reply_with_a_public_reply_only() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    let body = |trigger: &str, action: Value| {
        json!({"name": "Thanks", "trigger": trigger,
            "conditions": {"account_ids": [e.account]}, "actions": [action]})
    };
    // No DM, no follow trigger: Threads has neither.
    let res = e
        .post(
            "/v1/automations",
            body("comment_received", json!({"type": "send_dm", "text": "hi"})),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "threads_no_dm");
    let res = e
        .post(
            "/v1/automations",
            body("new_follower", json!({"type": "send_dm", "text": "hi"})),
        )
        .await;
    assert_eq!(res.json::<Value>()["error"], "threads_unsupported_trigger");
    // 126 emoji are 504 bytes: over Threads' 500.
    let long = "😀".repeat(126);
    let res = e
        .post(
            "/v1/automations",
            body(
                "comment_received",
                json!({"type": "reply_publicly", "text": long}),
            ),
        )
        .await;
    assert_eq!(res.json::<Value>()["error"], "invalid_text");
    let res = e
        .post(
            "/v1/automations",
            body(
                "comment_received",
                json!({"type": "reply_publicly", "text": "thanks!"}),
            ),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let id = res.json::<Value>()["id"].as_str().unwrap().to_owned();
    // A like does not exist on Threads; hiding a reply directly under our post does.
    let res = e
        .post(
            "/v1/automations",
            body("comment_received", json!({"type": "like_comment"})),
        )
        .await;
    assert_eq!(res.json::<Value>()["error"], "threads_no_like");
    let res = e
        .post(
            "/v1/automations",
            body("comment_received", json!({"type": "hide_comment"})),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let hide = res.json::<Value>()["id"].as_str().unwrap().to_owned();
    e.sql(&format!(
        "UPDATE automations SET activated_at = now() - interval '3 days' WHERE id IN ('{id}', '{hide}')"
    ))
    .await;
    e.mock.conversations.lock().unwrap().get_mut("100").unwrap()["data"]
        .as_array_mut()
        .unwrap()
        .insert(0, reply("205", "gus", "100", 1));
    e.tick(false).await;
    e.settled().await;
    let made = e.mock.seen("POST", "/v1.0/1/threads");
    assert_eq!(made.len(), 1, "one reply, for the new reply only");
    assert!(made[0].1.contains("reply_to_id=205") && made[0].1.contains("thanks"));
    // The second automation hid that reply (and only that one) through manage_reply.
    let hid = e.mock.seen("POST", "/v1.0/205/manage_reply");
    assert_eq!(hid.len(), 1);
    assert!(hid[0].1.contains("hide=true"));
    assert_eq!(e.mock.seen("POST", "/v1.0/1/threads_publish").len(), 1);
    // The old ones were never answered or hidden.
    e.tick(true).await;
    assert_eq!(e.mock.seen("POST", "/v1.0/1/threads").len(), 1);
    assert!(e.mock.seen("POST", "/v1.0/200/manage_reply").is_empty());
}

#[tokio::test]
#[serial]
async fn a_person_replies_from_the_inbox_within_threads_limit() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    let item = e.item("200").await;
    let path = format!("/v1/inbox-items/{item}/reply");
    // 501 characters, and 126 emoji (504 bytes, though only 126 characters), do not fit.
    for text in ["a".repeat(501), "😀".repeat(126)] {
        let res = e.post(&path, json!({"text": text})).await;
        assert_eq!(res.status_code(), 422);
        assert_eq!(res.json::<Value>()["error"], "invalid_text");
    }
    assert_eq!(e.mock.seen("POST", "/v1.0/1/threads").len(), 0);
    let text = format!("{}😀", "a".repeat(496));
    let res = e.post(&path, json!({"text": text})).await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let made = e.mock.seen("POST", "/v1.0/1/threads");
    assert!(made[0].1.contains("reply_to_id=200"));
    let item_json = res.json::<Value>();
    assert_eq!(item_json["replies"][0]["remote_id"], "R1");
    // A rate limit says so, and a dead token tells the person to connect again and flags it.
    e.mock.mode.store(3, Ordering::SeqCst);
    let res = e.post(&path, json!({"text": "again"})).await;
    assert_eq!(res.status_code(), 429, "a rate limit is told as one");
    assert_eq!(res.json::<Value>()["error"], "rate_limited");
    e.mock.mode.store(5, Ordering::SeqCst);
    let other = e.item("203").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{other}/reply"),
            json!({"text": "hi"}),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    let got = res.json::<Value>();
    assert_eq!(got["error"], "threads_reconnect_required");
    assert!(got["message"]
        .as_str()
        .unwrap()
        .contains("Connect the account again"));
    assert_eq!(e.meta().await["reconnect"], true);
}

#[tokio::test]
#[serial]
async fn a_queued_reply_is_answered_at_once_then_sent_in_the_background() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    let item = e.item("200").await;
    let queue = format!("/v1/inbox-items/{item}/reply-jobs");
    let res = e.post(&queue, json!({"text": "queued hello"})).await;
    assert_eq!(res.status_code(), 202, "{}", res.text());
    let job = res.json::<Value>();
    assert_eq!(job["state"], "queued");
    let id = job["id"].as_str().unwrap().to_owned();
    // Another reply to the item while this one is queued or going out is refused, never doubled.
    let again = e.post(&queue, json!({"text": "twice"})).await;
    let ended = e.ended(&id).await;
    assert_eq!(ended["state"], "sent", "{ended}");
    assert_eq!(ended["item"]["replies"][0]["text"], "queued hello");
    if again.status_code() == 409 {
        assert_eq!(again.json::<Value>()["error"], "reply_in_progress");
    }
    let made = e.mock.seen("POST", "/v1.0/1/threads");
    assert_eq!(made.len(), 1, "one reply went out");
    assert!(made[0].1.contains("reply_to_id=200") && made[0].1.contains("queued"));
    let item_json = e
        .get(&format!("/v1/inbox-items/{item}"))
        .await
        .json::<Value>();
    assert_eq!(item_json["replies"][0]["text"], "queued hello");
    assert!(
        item_json.get("pending_reply").is_none(),
        "finished jobs are not pending"
    );
    // A refusal comes back as a failed job with what the reply route would have said.
    e.mock.mode.store(5, Ordering::SeqCst);
    let other = e.item("203").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{other}/reply-jobs"),
            json!({"text": "hi"}),
        )
        .await;
    assert_eq!(res.status_code(), 202);
    let ended = e.ended(res.json::<Value>()["id"].as_str().unwrap()).await;
    assert_eq!(ended["state"], "failed");
    assert_eq!(ended["status"], 422);
    assert_eq!(ended["error"], "threads_reconnect_required");
    assert!(ended["message"]
        .as_str()
        .unwrap()
        .contains("Connect the account again"));
    // A publish that failed without saying whether the reply went up ends unsure, with its words,
    // so the screen offers Send again after a check, never a plain Retry.
    e.mock.mode.store(7, Ordering::SeqCst);
    let res = e
        .post(
            &format!("/v1/inbox-items/{other}/reply-jobs"),
            json!({"text": "hi"}),
        )
        .await;
    let ended = e.ended(res.json::<Value>()["id"].as_str().unwrap()).await;
    assert_eq!(ended["state"], "unsure", "{ended}");
    assert_eq!(ended["error"], "threads_unsure");
    let words = ended["message"].as_str().unwrap();
    assert!(words.contains("An unknown error has occurred"), "{words}");
    assert!(
        words.contains("check Threads before trying again"),
        "{words}"
    );
    // A rate limit on the same step sent nothing, so it stays failed.
    e.mock.mode.store(8, Ordering::SeqCst);
    let res = e
        .post(
            &format!("/v1/inbox-items/{other}/reply-jobs"),
            json!({"text": "hi"}),
        )
        .await;
    let ended = e.ended(res.json::<Value>()["id"].as_str().unwrap()).await;
    assert_eq!(
        (ended["state"].as_str(), ended["error"].as_str()),
        (Some("failed"), Some("rate_limited"))
    );
    e.mock.mode.store(0, Ordering::SeqCst);
    // A text that does not fit fails the job, not the queueing.
    let res = e.post(&queue, json!({"text": "a".repeat(501)})).await;
    assert_eq!(res.status_code(), 202);
    let ended = e.ended(res.json::<Value>()["id"].as_str().unwrap()).await;
    assert_eq!(
        (ended["state"].as_str(), ended["error"].as_str()),
        (Some("failed"), Some("invalid_text"))
    );
    // The sweep marks a send that was cut off, and leaves the rest alone.
    e.sql(&format!(
        "INSERT INTO reply_jobs (id, team_id, inbox_item_id, user_id, input, state, started_at) \
         SELECT gen_random_uuid(), team_id, id, NULL, '{{\"text\":\"x\"}}', 'sending', now() - interval '11 minutes' \
         FROM inbox_items WHERE id = '{other}'"
    ))
    .await;
    app::jobs::reply_jobs::sweep(&e.state).await.unwrap();
    let cut =
        e.db.query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "SELECT state FROM reply_jobs WHERE inbox_item_id = '{other}' AND state = 'unsure'"
            ),
        ))
        .await
        .unwrap();
    assert!(cut.is_some(), "a send cut off long ago is unsure");
    // Another team's job is not readable.
    assert_eq!(
        e.get(&format!("/v1/reply-jobs/{}", Uuid::now_v7()))
            .await
            .status_code(),
        404
    );
    // A reply queued or sending is on the item itself, with what it will post, so a reloaded
    // page keeps showing it as Sending.
    let pending = Uuid::now_v7();
    e.sql(&format!(
        "INSERT INTO reply_jobs (id, team_id, inbox_item_id, user_id, input, state, started_at) \
         SELECT '{pending}', team_id, id, NULL, \
           '{{\"text\":\"still going\",\"images\":[{{\"url\":\"https://brain.test/a.png\",\"alt\":\"A cat\"}}]}}', \
           'sending', now() FROM inbox_items WHERE id = '{item}'"
    ))
    .await;
    let seen = e
        .get(&format!("/v1/inbox-items/{item}"))
        .await
        .json::<Value>();
    assert_eq!(seen["pending_reply"]["id"], json!(pending.to_string()));
    assert_eq!(seen["pending_reply"]["state"], "sending");
    assert_eq!(seen["pending_reply"]["input"]["text"], "still going");
    assert_eq!(
        seen["pending_reply"]["input"]["images"][0]["url"],
        "https://brain.test/a.png"
    );
    assert_eq!(seen["pending_reply"]["input"]["images"][0]["alt"], "A cat");
    // A job that ended failed or unsure is not pending; the page shows the item as it was.
    e.sql(&format!(
        "UPDATE reply_jobs SET state = 'failed', status = 422, error = 'invalid_text', \
         finished_at = now() WHERE id = '{pending}'"
    ))
    .await;
    let seen = e
        .get(&format!("/v1/inbox-items/{item}"))
        .await
        .json::<Value>();
    assert!(seen.get("pending_reply").is_none(), "{seen}");
}

#[tokio::test]
#[serial]
async fn hiding_is_confirmed_logged_and_only_for_replies_under_our_post() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    let (direct, nested, mention) = (
        e.item("200").await,
        e.item("203").await,
        e.item("300").await,
    );
    let path = |id: Uuid| format!("/v1/inbox-items/{id}/actions");
    let res = e.post(&path(direct), json!({"action": "hide_reply"})).await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "confirm_required");
    assert_eq!(e.mock.seen("POST", "/v1.0/200/manage_reply").len(), 0);
    let res = e
        .post(
            &path(direct),
            json!({"action": "hide_reply", "confirm": true}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let calls = e.mock.seen("POST", "/v1.0/200/manage_reply");
    assert!(calls[0].1.contains("hide=true"));
    let res = e
        .post(
            &path(direct),
            json!({"action": "unhide_reply", "confirm": true}),
        )
        .await;
    assert_eq!(res.status_code(), 200);
    assert!(e.mock.seen("POST", "/v1.0/200/manage_reply")[1]
        .1
        .contains("hide=false"));
    // Both are in the log, newest first, and the reply is shown again.
    let got =
        e.s.get(&path(direct))
            .add_header("cookie", e.cookie.clone())
            .await
            .json::<Value>();
    assert_eq!(got["log"][0]["action"], "unhide_reply");
    assert_eq!(got["log"][1]["action"], "hide_reply");
    assert_eq!(got["hidden"], false);
    // A reply under our own reply is nested, a mention is not under our post, and a like does
    // not exist for apps: each is refused before Threads is asked, and the refusal is logged.
    for (id, action, code) in [
        (nested, "hide_reply", "threads_nested"),
        (mention, "hide_reply", "not_our_thread"),
        (direct, "like", "threads_no_action"),
        (direct, "block_author", "threads_no_action"),
    ] {
        let res = e
            .post(&path(id), json!({"action": action, "confirm": true}))
            .await;
        assert_eq!(res.status_code(), 422, "{action}");
        assert_eq!(res.json::<Value>()["error"], code, "{action}");
    }
    assert_eq!(e.mock.seen("POST", "/v1.0/203/manage_reply").len(), 0);
}

#[tokio::test]
#[serial]
async fn a_thread_shows_the_posts_above_a_reply() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    {
        let mut n = e.mock.nodes.lock().unwrap();
        n.insert("201".into(), reply("201", "us", "100", 58));
        n.insert(
            "100".into(),
            json!({"id": "100", "text": "our post", "username": "us", "timestamp": ago(60 * 24),
                "is_reply": false, "media_type": "TEXT_POST"}),
        );
    }
    let item = e.item("203").await;
    let res =
        e.s.get(&format!("/v1/inbox-items/{item}/thread"))
            .add_header("cookie", e.cookie.clone())
            .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>();
    let ids: Vec<&str> = got["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["uri"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["100", "201"],
        "the root first, the post answered last"
    );
    assert_eq!(got["posts"][0]["text"], "our post");
    assert_eq!(got["posts"][1]["author"]["handle"], "us");
    assert_eq!(got["truncated"], false);
}

#[tokio::test]
#[serial]
async fn a_dead_token_a_missing_permission_and_a_rate_limit_each_get_their_own_handling() {
    // A dead token flags the account and pauses reading.
    let e = env().await;
    e.mock.mode.store(1, Ordering::SeqCst);
    threads_inbox::tick(&e.state).await.unwrap();
    assert_eq!(e.meta().await["reconnect"], true);
    assert!(e.items().await.is_empty());

    // An account connected before replies existed: Threads refuses the reads once, the account
    // says so, and it is left alone until it reconnects (a reconnect replaces `meta`).
    let e = env().await;
    e.mock.mode.store(2, Ordering::SeqCst);
    threads_inbox::tick(&e.state).await.unwrap();
    assert_eq!(e.meta().await["replies_denied"], true);
    let list =
        e.s.get("/v1/connections")
            .add_header("cookie", e.cookie.clone())
            .await
            .json::<Value>();
    let ours = list
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == e.account.to_string())
        .unwrap()
        .clone();
    assert_eq!(ours["replies_denied"], true);
    let calls = e.mock.count();
    e.tick(true).await;
    assert_eq!(
        e.mock.count(),
        calls,
        "an account known to lack the permission is not read"
    );
    e.sql(&format!(
        "UPDATE social_accounts SET meta = '{{}}' WHERE id = '{}'",
        e.account
    ))
    .await;
    e.mock.mode.store(0, Ordering::SeqCst);
    e.tick(true).await;
    assert!(!e.items().await.is_empty());

    // One post's conversation refused (the probe passed) is skipped, not taken as a missing permission.
    let e = env().await;
    e.mock.mode.store(6, Ordering::SeqCst);
    threads_inbox::tick(&e.state).await.unwrap();
    assert!(e.meta().await["replies_denied"].is_null());
    // Ann's reply is also in the mentions, so it comes in as one when its conversation could not be read.
    assert_eq!(
        kinds(&e.items().await),
        [("mention", "200"), ("mention", "300")]
    );

    // Missing mentions permission alone keeps the replies coming.
    let e = env().await;
    e.mock.mode.store(4, Ordering::SeqCst);
    threads_inbox::tick(&e.state).await.unwrap();
    assert_eq!(
        kinds(&e.items().await),
        [("comment", "200"), ("comment", "203")]
    );
    assert_eq!(e.meta().await["mentions_denied"], true);
    assert!(e.meta().await["replies_denied"].is_null());

    // A rate limit holds the account back for a few minutes.
    let e = env().await;
    e.mock.mode.store(3, Ordering::SeqCst);
    threads_inbox::tick(&e.state).await.unwrap();
    let sql = format!(
        "SELECT inbox_retry_at > now() AS held FROM social_accounts WHERE id = '{}'",
        e.account
    );
    let r =
        e.db.query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap();
    assert!(r.try_get::<bool>("", "held").unwrap());
}

#[tokio::test]
#[serial]
async fn the_webhook_hints_an_early_read_and_checks_its_signature() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    // The handshake.
    let res =
        e.s.get("/webhooks/threads?hub.mode=subscribe&hub.verify_token=hook&hub.challenge=42")
            .await;
    res.assert_status_ok();
    assert_eq!(res.text(), "42");
    let res =
        e.s.get("/webhooks/threads?hub.mode=subscribe&hub.verify_token=nope&hub.challenge=42")
            .await;
    assert_eq!(res.status_code(), 403);
    let payload = json!({"app_id": "app", "topic": "moderate", "target_id": "9",
        "values": [{"field": "replies", "value": {"id": "9", "root_post": {"id": "100", "owner_id": "1"}}}]});
    let body = serde_json::to_vec(&payload).unwrap();
    let due = |e: &Env| {
        let sql = format!(
            "SELECT threads_synced_at < now() - interval '4 minutes' AS due FROM social_accounts WHERE id = '{}'",
            e.account
        );
        let db = e.db.clone();
        async move {
            let r = db
                .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
                .await
                .unwrap()
                .unwrap();
            r.try_get::<bool>("", "due").unwrap()
        }
    };
    assert!(!due(&e).await);
    // A wrong signature changes nothing.
    let res =
        e.s.post("/webhooks/threads")
            .content_type("application/json")
            .add_header("x-hub-signature-256", "sha256=00")
            .bytes(body.clone().into())
            .await;
    assert_eq!(res.status_code(), 403);
    assert!(!due(&e).await);
    // The throttle: an account read a moment ago is not asked for again.
    let sig = socialreins_core::webhook::sign_sha256("secret", &body);
    let res =
        e.s.post("/webhooks/threads")
            .content_type("application/json")
            .add_header("x-hub-signature-256", sig.clone())
            .bytes(body.clone().into())
            .await;
    assert_eq!(res.status_code(), 200);
    assert!(!due(&e).await);
    e.sql(&format!(
        "UPDATE social_accounts SET threads_synced_at = now() - interval '1 minute' WHERE id = '{}'",
        e.account
    ))
    .await;
    let res =
        e.s.post("/webhooks/threads")
            .content_type("application/json")
            .add_header("x-hub-signature-256", sig)
            .bytes(body.into())
            .await;
    assert_eq!(res.status_code(), 200);
    assert!(due(&e).await, "the delivery made the account due");
    // Nothing is stored by a delivery.
    assert_eq!(e.items().await.len(), 3);
    let _ = e.team;
}

// Automations on Threads: conditions, the loop guard, reply controls and "Test this automation".

impl Env {
    /// An automation on this account (`extra` merged into the body), active since 3 days ago.
    async fn automation(&self, trigger: &str, actions: Value, conditions: Value) -> String {
        let mut cond = json!({"account_ids": [self.account]});
        for (k, v) in conditions.as_object().into_iter().flatten() {
            cond[k] = v.clone();
        }
        let body = json!({"name": "t", "trigger": trigger, "conditions": cond, "actions": actions});
        let res = self.post("/v1/automations", body).await;
        assert_eq!(res.status_code(), 201, "{}", res.text());
        let id = res.json::<Value>()["id"].as_str().unwrap().to_owned();
        self.sql(&format!(
            "UPDATE automations SET activated_at = now() - interval '3 days' WHERE id = '{id}'"
        ))
        .await;
        id
    }
    /// (status, reason) of the automation's runs, oldest first.
    async fn runs(&self, id: &str) -> Vec<(String, Option<String>)> {
        let res = self
            .s
            .get(&format!("/v1/automations/{id}/runs"))
            .add_header("cookie", self.cookie.clone())
            .await;
        let mut runs: Vec<_> = res.json::<Value>()["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["status"].as_str().unwrap().to_owned(),
                    r["reason"].as_str().map(str::to_owned),
                )
            })
            .collect();
        runs.reverse();
        runs
    }
    /// Puts `replies` (newest first) under post 100 and reads them in.
    async fn arrive(&self, replies: Vec<Value>) {
        {
            let mut c = self.mock.conversations.lock().unwrap();
            let all = c.get_mut("100").unwrap();
            let list = all["data"].as_array_mut().unwrap();
            for r in replies.into_iter().rev() {
                list.insert(0, r);
            }
        }
        self.tick(false).await;
        self.settled().await;
    }
}

#[tokio::test]
#[serial]
async fn conditions_choose_the_post_the_words_and_the_first_reply_of_a_person() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    // Only under another post, so nothing here matches.
    let other = e
        .automation(
            "comment_received",
            json!([{"type": "reply_publicly", "text": "other"}]),
            json!({"post_remote_ids": ["101"]}),
        )
        .await;
    // Under post 100, with a word, once per person, on every weekday.
    let wanted = e
        .automation(
            "comment_received",
            json!([{"type": "reply_publicly", "text": "thanks"}]),
            json!({"post_remote_ids": ["100"], "keywords": ["guide"], "first_per_author": true,
                "when": {"zone": "UTC", "weekdays": [0, 1, 2, 3, 4, 5, 6]}}),
        )
        .await;
    let mut a = reply("301", "hal", "100", 2);
    a["text"] = "send the GUIDE please".into();
    let mut b = reply("302", "ida", "100", 2);
    b["text"] = "nice post".into();
    let mut c = reply("303", "hal", "100", 1);
    c["text"] = "guide again".into();
    e.arrive(vec![c, b, a]).await;
    let made = e.mock.seen("POST", "/v1.0/1/threads");
    assert_eq!(made.len(), 1, "one reply: the keyword, once for hal");
    assert!(made[0].1.contains("reply_to_id=301") && made[0].1.contains("thanks"));
    assert_eq!(e.runs(&wanted).await, vec![("sent".into(), None)]);
    assert!(e.runs(&other).await.is_empty());
    // A weekday that is not today stops it, and the run log's miss list says so.
    let day = chrono::Datelike::weekday(&Utc::now()).num_days_from_monday() as u8;
    let never = (day + 1) % 7;
    e.sql(&format!(
        "UPDATE automations SET conditions = jsonb_set(conditions, '{{when}}', \
         '{{\"zone\": \"UTC\", \"weekdays\": [{never}]}}') WHERE id = '{wanted}'"
    ))
    .await;
    let mut d = reply("304", "jo", "100", 1);
    d["text"] = "guide".into();
    e.arrive(vec![d]).await;
    assert_eq!(e.mock.seen("POST", "/v1.0/1/threads").len(), 1);
}

#[tokio::test]
#[serial]
async fn a_renamed_account_is_found_again_by_its_new_username() {
    let e = env().await;
    e.mock
        .nodes
        .lock()
        .unwrap()
        .insert("me".into(), json!({"id": "1", "username": "us_renamed"}));
    threads_inbox::tick(&e.state).await.unwrap();
    let sql = format!(
        "SELECT handle FROM social_accounts WHERE id = '{}'",
        e.account
    );
    let r =
        e.db.query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(r.try_get::<String>("", "handle").unwrap(), "us_renamed");
}

#[tokio::test]
#[serial]
async fn nothing_answers_our_own_accounts_or_another_teams() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    // A second Threads account of this team, and one of another team, by handle.
    let other_team = Uuid::now_v7();
    // A team code: 6 of the letters and digits teams use.
    let letters = b"abcdefghjkmnpqrstuvwxyz23456789";
    let code: String = other_team.as_bytes()[10..16]
        .iter()
        .map(|b| letters[*b as usize % letters.len()] as char)
        .collect();
    e.sql(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{other_team}', 'other', '{code}'); \
         INSERT INTO social_accounts (id, team_id, provider, external_id, handle, access_token, meta) VALUES \
         (gen_random_uuid(), '{}', 'threads', '2', 'sister', '\\x00', '{{\"reconnect\": true}}'), \
         (gen_random_uuid(), '{other_team}', 'threads', '3', 'Stranger', '\\x00', '{{\"reconnect\": true}}')",
        e.team
    ))
    .await;
    let id = e
        .automation(
            "comment_received",
            json!([{"type": "reply_publicly", "text": "thanks"}]),
            json!({}),
        )
        .await;
    e.arrive(vec![
        reply("311", "sister", "100", 3),
        reply("312", "stranger", "100", 2),
        reply("313", "kim", "100", 1),
    ])
    .await;
    // Only kim, who is nobody's account, is answered.
    let made = e.mock.seen("POST", "/v1.0/1/threads");
    assert_eq!(made.len(), 1);
    assert!(made[0].1.contains("reply_to_id=313"));
    let mut runs = e.runs(&id).await;
    runs.sort();
    assert_eq!(
        runs,
        vec![
            ("sent".into(), None),
            ("skipped".into(), Some("connected_account".into())),
            ("skipped".into(), Some("own_account".into())),
        ]
    );
}

#[tokio::test]
#[serial]
async fn a_post_that_only_its_author_takes_replies_to_is_not_answered() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    e.mock.nodes.lock().unwrap().insert(
        "300".into(),
        json!({"id": "300", "reply_audience": "PARENT_POST_AUTHOR_ONLY"}),
    );
    let item = e.item("300").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{item}/reply"),
            json!({"text": "hi"}),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "threads_replies_closed");
    assert_eq!(e.mock.seen("POST", "/v1.0/1/threads").len(), 0);
    // An open post, or one Threads does not say anything of, is tried.
    e.mock.nodes.lock().unwrap().insert(
        "300".into(),
        json!({"id": "300", "reply_audience": "EVERYONE"}),
    );
    let res = e
        .post(
            &format!("/v1/inbox-items/{item}/reply"),
            json!({"text": "hi"}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
}

#[tokio::test]
#[serial]
async fn test_this_automation_plans_what_threads_can_do() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    let test = |actions: Value, trigger: &str| {
        json!({"automation": {"name": "t", "trigger": trigger,
            "conditions": {"account_ids": [e.account]}, "actions": actions},
            "sample": {"account_id": e.account, "text": "hello"}})
    };
    // Saved or tested, a DM or a like is refused with a code.
    for (actions, code) in [
        (json!([{"type": "send_dm", "text": "hi"}]), "threads_no_dm"),
        (json!([{"type": "like_comment"}]), "threads_no_like"),
    ] {
        let res = e
            .post(
                "/v1/automations/test",
                test(actions.clone(), "comment_received"),
            )
            .await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        assert_eq!(res.json::<Value>()["error"], code);
        let res = e
            .post(
                "/v1/automations",
                test(actions, "comment_received")["automation"].clone(),
            )
            .await;
        assert_eq!(res.json::<Value>()["error"], code);
    }
    let res = e
        .post(
            "/v1/automations/test",
            test(
                json!([{"type": "reply_publicly", "text": "thanks"}, {"type": "hide_comment"},
                    {"type": "tag_contact", "tag": "fan"}, {"type": "notify_team"}]),
                "comment_received",
            ),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let got = res.json::<Value>();
    let steps: Vec<(&str, &str)> = got["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["type"].as_str().unwrap(), s["status"].as_str().unwrap()))
        .collect();
    assert_eq!(
        steps,
        [
            ("reply_publicly", "would_send"),
            ("hide_comment", "would_do"),
            ("tag_contact", "would_tag"),
            ("notify_team", "would_do"),
        ]
    );
    // 126 emoji are 504 bytes: too long for Threads, though only 126 characters.
    let res = e
        .post(
            "/v1/automations/test",
            test(
                json!([{"type": "reply_publicly", "text": "😀".repeat(126)}]),
                "comment_received",
            ),
        )
        .await;
    assert_eq!(res.status_code(), 422, "{}", res.text());
}

#[tokio::test]
#[serial]
async fn one_tick_reads_every_account_that_is_due_across_chunks() {
    let e = env().await;
    // 40 accounts, 10 of them read before (the others never): the mock knows only account 1, so
    // their reads fail after the first call, which is enough to see that each was reached.
    for i in 0..40 {
        let synced = if i < 10 {
            "now() - make_interval(mins => 10 + $3)"
        } else {
            "NULL"
        };
        e.db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, \
                 access_token, token_expires_at, meta, created_at, threads_synced_at) VALUES \
                 ($1, $2, 'threads', $4, 'x', $5, now() + interval '40 days', '{{}}', \
                 now() - interval '30 days', {synced})"
            ),
            vec![
                Uuid::now_v7().into(),
                e.team.into(),
                i.into(),
                format!("e{i}").into(),
                e.state.cipher.encrypt(b"ttok").into(),
            ],
        ))
        .await
        .unwrap();
    }
    threads_inbox::tick(&e.state).await.unwrap();
    let calls = e.mock.calls.lock().unwrap().clone();
    for i in 0..40 {
        let prefix = format!("/v1.0/e{i}/");
        assert!(
            calls.iter().any(|c| c.1.starts_with(&prefix)),
            "account e{i} was not read in the tick"
        );
    }
    let r =
        e.db.query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "SELECT count(*) AS n FROM social_accounts WHERE team_id = '{}' \
                 AND provider = 'threads' AND threads_synced_at < now() - interval '1 minute'",
                e.team
            ),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.try_get::<i64>("", "n").unwrap(), 0, "all were stamped");
}

/// A Threads post cut off midway ("may have posted") is settled by looking at the account:
/// found with the same text, it is published with its link; nothing posted in its window, it
/// fails as retryable; another post in the window leaves it to the owner.
#[tokio::test]
#[serial]
async fn a_cut_off_post_is_settled_by_looking_at_the_account() {
    use app::jobs::unknown_outcome;
    let e = env().await;
    let set = Uuid::now_v7();
    e.sql(&format!(
        "INSERT INTO social_sets (id, team_id, name) VALUES ('{set}', '{}', 'u-{set}')",
        e.team
    ))
    .await;
    let stuck = "Unknown, check the account: publishing stopped midway and it may have posted.";
    let mut rows = Vec::new();
    for body in ["went out", "never went", "unsure"] {
        let (post, target) = (Uuid::now_v7(), Uuid::now_v7());
        e.sql(&format!(
            "INSERT INTO posts (id, team_id, social_set_id, platform, status, body, scheduled_at) \
             VALUES ('{post}', '{}', '{set}', 'threads', 'failed', '{body}', \
             now() - interval '40 minutes'); \
             INSERT INTO post_targets (id, post_id, social_account_id, status, error, updated_at) \
             VALUES ('{target}', '{post}', '{}', 'failed', '{stuck}', now() - interval '5 minutes')",
            e.team, e.account
        ))
        .await;
        rows.push((post, target));
    }
    let read = |t: Uuid| {
        let db = e.db.clone();
        async move {
            let r = db
                .query_one_raw(Statement::from_string(
                    DbBackend::Postgres,
                    format!(
                        "SELECT t.status, t.remote_id, t.remote_url, t.error, p.status AS post \
                         FROM post_targets t JOIN posts p ON p.id = t.post_id WHERE t.id = '{t}'"
                    ),
                ))
                .await
                .unwrap()
                .unwrap();
            let s = |k: &str| r.try_get::<Option<String>>("", k).unwrap();
            (
                s("status"),
                s("remote_id"),
                s("remote_url"),
                s("error"),
                s("post"),
            )
        }
    };
    // Round 1: the account shows "went out" in the window (and its later copy outside it).
    *e.mock.posts.lock().unwrap() = json!({"data": [
        {"id": "900", "text": "went out", "timestamp": ago(30),
         "permalink": "https://www.threads.com/@us/post/900"},
        {"id": "901", "text": "unsure copy", "timestamp": ago(-60)}]});
    let (up, _) = unknown_outcome::tick(&e.state).await.unwrap();
    assert!(up >= 1);
    let calls = e.mock.seen("GET", "/v1.0/1/threads");
    assert!(calls
        .iter()
        .any(|c| c.0.contains("since=") && c.0.contains("until=")));
    let went = read(rows[0].1).await;
    assert_eq!(went.0.as_deref(), Some("published"));
    assert_eq!(went.1.as_deref(), Some("900"));
    assert_eq!(
        went.2.as_deref(),
        Some("https://www.threads.com/@us/post/900")
    );
    assert_eq!(went.3, None);
    assert_eq!(went.4.as_deref(), Some("published"));
    // The same answer leaves the other two as they were: "went out" is not their text.
    for &(_, t) in &rows[1..] {
        assert_eq!(read(t).await.3.as_deref(), Some(stuck));
    }
    // Round 2: nothing in the window. Both left fail as retryable, nothing is resent.
    *e.mock.posts.lock().unwrap() = json!({"data": []});
    unknown_outcome::tick(&e.state).await.unwrap();
    for &(_, t) in &rows[1..] {
        let r = read(t).await;
        assert_eq!(r.0.as_deref(), Some("failed"));
        assert_eq!(r.3, Some(unknown_outcome::not_posted("Threads")));
        assert!(!app::services::publish::outcome_unknown(r.3.as_deref()));
        assert_eq!(r.4.as_deref(), Some("failed"));
    }
    assert!(
        e.mock.seen("POST", "/v1.0/1/threads").is_empty(),
        "nothing was published"
    );
}

#[tokio::test]
#[serial]
async fn the_slow_pass_reads_the_older_posts_where_the_account_replied() {
    let env = env().await;
    // Six threads from 20 days ago, each still holding an unanswered reply; the mock answers
    // each with the account's own reply under that person's reply.
    for n in 600..606 {
        let root = n.to_string();
        env.old_reply(&format!("c-{root}"), &root, 20, false).await;
        env.mock.conversations.lock().unwrap().insert(
            root.clone(),
            json!({"data": [reply(&format!("own-{root}"), "us", &format!("c-{root}"), 60 * 24 * 9)]}),
        );
    }
    // One whose only reply is answered here already: never read.
    env.old_reply("c-610", "610", 20, true).await;
    env.mock
        .conversations
        .lock()
        .unwrap()
        .insert("610".into(), json!({"data": []}));

    let asked = |root: &str| {
        env.mock
            .seen("GET", &format!("/v1.0/{root}/conversation"))
            .len()
    };

    env.tick(false).await;
    // Five a round, the budget of one tick.
    for root in ["600", "601", "602", "603", "604"] {
        assert_eq!(asked(root), 1, "{root}");
    }
    assert_eq!(asked("605"), 0);
    assert_eq!(asked("610"), 0);
    // The reply the account wrote there answers the person's reply it is under.
    assert!(env.replied("c-600").await);
    assert_eq!(env.older_cursor().await, Some("604".to_owned()));
    // Not due again for 6 hours.
    env.tick(false).await;
    assert_eq!(asked("605"), 0);
    // The next round resumes at the sixth, then starts over after it.
    env.reset_older().await;
    env.tick(false).await;
    assert_eq!(asked("605"), 1);
    for root in ["600", "601", "602", "603", "604"] {
        assert_eq!(asked(root), 1, "{root}");
    }
    assert_eq!(asked("610"), 0);
    assert_eq!(env.older_cursor().await, None);
}

/// Threads says nothing of a new reply under an old post, so the slow pass looks there too.
#[tokio::test]
#[serial]
async fn the_slow_pass_reads_the_teams_own_older_posts_in_turns() {
    let env = env().await;
    let set = Uuid::now_v7();
    env.sql(&format!(
        "INSERT INTO social_sets (id, team_id, name) VALUES ('{set}', '{}', 'u-{set}')",
        env.team
    ))
    .await;
    // Ten fit one round, so every turn is the same one; one is too old and one the full pass's.
    for (root, days) in (700..710).map(|n| (n, 30)).chain([(710, 100), (711, 3)]) {
        let post = Uuid::now_v7();
        env.sql(&format!(
            "INSERT INTO posts (id, team_id, social_set_id, platform, status, body, scheduled_at) \
             VALUES ('{post}', '{}', '{set}', 'threads', 'published', 'x', now()); \
             INSERT INTO post_targets (id, post_id, social_account_id, status, remote_id, \
             published_at) VALUES ('{}', '{post}', '{}', 'published', '{root}', \
             now() - interval '{days} days')",
            env.team,
            Uuid::now_v7(),
            env.account
        ))
        .await;
        let root = root.to_string();
        env.mock.conversations.lock().unwrap().insert(
            root.clone(),
            json!({"data": [reply(&format!("late-{root}"), "ann", &root, 60)]}),
        );
    }
    env.tick(false).await;
    let kept: Vec<String> = env.items().await.into_iter().map(|i| i.1).collect();
    for root in 700..710 {
        assert!(kept.contains(&format!("late-{root}")), "{root}: {kept:?}");
    }
    assert!(!kept.contains(&"late-710".to_owned()), "{kept:?}");
    assert!(!kept.contains(&"late-711".to_owned()), "{kept:?}");
    // Not due again for 6 hours.
    env.tick(false).await;
    let asked = env.mock.seen("GET", "/v1.0/700/conversation");
    assert_eq!(asked.len(), 1);
}

/// Each list of a pass that breaks off is read again by a later one: nothing is marked read.
#[tokio::test]
#[serial]
async fn a_list_that_breaks_off_loses_nothing() {
    // Reply 200 names the account too, so the mentions bring it as well.
    for (end, kept) in [
        ("/mentions", vec!["200", "203"]),
        ("/1/threads", vec!["200", "300"]),
        ("/conversation", vec!["200", "300"]),
    ] {
        let e = env().await;
        *e.mock.cut.lock().unwrap() = Some(end);
        threads_inbox::tick(&e.state).await.unwrap();
        let ids = |items: Vec<(String, String, Option<String>, bool)>| {
            items.into_iter().map(|i| i.1).collect::<Vec<_>>()
        };
        assert_eq!(ids(e.items().await), kept, "{end}");
        *e.mock.cut.lock().unwrap() = None;
        e.tick(false).await;
        assert_eq!(ids(e.items().await), ["200", "203", "300"], "{end}");
    }
}

#[tokio::test]
#[serial]
async fn a_hide_whose_answer_breaks_off_is_sent_once() {
    let e = env().await;
    threads_inbox::tick(&e.state).await.unwrap();
    *e.mock.cut.lock().unwrap() = Some("/manage_reply");
    let path = format!("/v1/inbox-items/{}/actions", e.item("200").await);
    let hide = json!({"action": "hide_reply", "confirm": true});
    let res = e.post(&path, hide).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(e.mock.seen("POST", "/v1.0/200/manage_reply").len(), 1);
}
