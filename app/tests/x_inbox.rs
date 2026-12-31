//! The X inbox against a mock X (no real X call): opt-in settings, the cost-aware poll (cursors,
//! budget, credits, no retry), what is stored, replies, DMs, actions and team credits. Needs
//! `DATABASE_URL` like the request tests.
#[path = "support/cut.rs"]
mod cut;
#[path = "support/entities.rs"]
mod entities;
#[path = "support/sql.rs"]
mod sql;
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc, Mutex,
};

use app::{config::Config, connect, state::AppState};

use app::services::connectors::x::X;

use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use app::services::x_inbox;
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
const ALL: &str = "tweet.read tweet.write users.read offline.access media dm.read dm.write like.write tweet.moderate.write";
const OLD: &str = "tweet.read tweet.write users.read offline.access media.write";

/// Takes a read by its path and query.
type Cut = fn(&str, &str) -> bool;

/// 0 works, 1 out of credits, 2 usage cap, 3 refuses DMs and posts (not allowed), 4 a failure,
/// 6 a server error on every write, 7 a 403 about a missing scope on reads, 8 a like waits.
#[derive(Default)]
struct Mock {
    mode: AtomicU8,
    /// (method, path, query, body)
    calls: Mutex<Vec<(String, String, String, Value)>>,
    /// Mentions come in two pages: the second (a `pagination_token`) is refused with a 429.
    paged: std::sync::atomic::AtomicBool,
    /// The second page, when it is not refused.
    older: Mutex<Option<Value>>,
    mentions: Mutex<Value>,
    dms: Mutex<Value>,
    /// A call whose path and query this takes gets half an answer.
    cut: Mutex<Option<Cut>>,
    /// What the AI model answers.
    ai: Mutex<String>,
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

async fn handler(State(m): State<Arc<Mock>>, method: Method, uri: Uri, body: Bytes) -> Response {
    let (path, query) = (
        uri.path().to_owned(),
        uri.query().unwrap_or_default().to_owned(),
    );
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    m.calls
        .lock()
        .unwrap()
        .push((method.to_string(), path.clone(), query.clone(), parsed));
    if m.cut.lock().unwrap().is_some_and(|cut| cut(&path, &query)) {
        return cut::cut();
    }
    match m.mode.load(Ordering::SeqCst) {
        1 => {
            let b = json!({"title": "CreditsDepleted", "detail": "Your app has no credits."});
            return (StatusCode::PAYMENT_REQUIRED, Json(b)).into_response();
        }
        2 => {
            let b = json!({"type": "https://api.x.com/2/problems/usage-capped"});
            return (StatusCode::TOO_MANY_REQUESTS, Json(b)).into_response();
        }
        3 if path.contains("messages") => {
            let b = json!({"type": "https://api.x.com/2/problems/dm-recipient-not-accepting",
                "detail": "This person does not accept your messages."});
            return (StatusCode::FORBIDDEN, Json(b)).into_response();
        }
        8 if path == "/2/users/1/likes" => {
            while m.mode.load(Ordering::SeqCst) == 8 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
        6 if method != Method::GET => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        7 if method == Method::GET => {
            let b = json!({"title": "Forbidden", "detail": "Missing required scope tweet.read"});
            return (StatusCode::FORBIDDEN, Json(b)).into_response();
        }
        3 | 4 if method != Method::GET => {
            let b = json!({"detail": "Nope."});
            return (StatusCode::FORBIDDEN, Json(b)).into_response();
        }
        _ => {}
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/2/users/1/mentions") if m.paged.load(Ordering::SeqCst) => {
            if query.contains("pagination_token") {
                return match m.older.lock().unwrap().clone() {
                    Some(page) => Json(page).into_response(),
                    None => StatusCode::TOO_MANY_REQUESTS.into_response(),
                };
            }
            let mut page = m.mentions.lock().unwrap().clone();
            page["meta"]["next_token"] = json!("n2");
            Json(page).into_response()
        }
        ("GET", "/2/users/1/mentions") if query.contains("since_id") => {
            Json(json!({"meta": {"result_count": 0}})).into_response()
        }
        ("GET", "/2/users/1/mentions") => Json(m.mentions.lock().unwrap().clone()).into_response(),
        ("GET", "/2/dm_events") => {
            let all = m.dms.lock().unwrap().clone();
            if query.contains("max_results=1&") || query.starts_with("max_results=1&") {
                let first = all["data"].as_array().and_then(|d| d.first().cloned());
                let mut one = all.clone();
                one["data"] = json!(first.into_iter().collect::<Vec<_>>());
                return Json(one).into_response();
            }
            Json(all).into_response()
        }
        ("POST", "/v1/messages") => {
            let text = m.ai.lock().unwrap().clone();
            Json(json!({"content": [{"type": "text", "text": text}]})).into_response()
        }
        ("POST", "/2/oauth2/token") => {
            Json(json!({"token_type": "bearer", "access_token": "renewed",
            "expires_in": 7200, "refresh_token": "r2"}))
            .into_response()
        }
        ("POST", p) if p.ends_with("/messages") => (
            StatusCode::CREATED,
            Json(json!({"data": {"dm_conversation_id": "7-1", "dm_event_id": "900"}})),
        )
            .into_response(),
        ("POST", "/2/tweets") => (
            StatusCode::CREATED,
            Json(json!({"data": {"id": "901", "text": "x"}})),
        )
            .into_response(),
        ("POST", p) if p.ends_with("/likes") => {
            Json(json!({"data": {"liked": true}})).into_response()
        }
        ("POST", p) if p.ends_with("/retweets") => {
            Json(json!({"data": {"retweeted": true}})).into_response()
        }
        ("PUT", p) if p.ends_with("/hidden") => {
            Json(json!({"data": {"hidden": true}})).into_response()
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

fn tweet(id: &str, author: &str, text: &str, reply_to: Option<(&str, &str)>) -> Value {
    let mut t = json!({"id": id, "text": text, "author_id": author,
        "created_at": recent(5), "conversation_id": "100"});
    if let Some((tweet, user)) = reply_to {
        t["in_reply_to_user_id"] = json!(user);
        t["referenced_tweets"] = json!([{"type": "replied_to", "id": tweet}]);
    }
    t
}

fn users() -> Value {
    json!([{"id": "7", "username": "ann", "name": "Ann"}, {"id": "8", "username": "bob", "name": "Bob"},
           {"id": "1", "username": "us", "name": "Us"}])
}

async fn env(scope: &str, billing: bool) -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    *mock.mentions.lock().unwrap() = json!({
        "data": [
            tweet("30", "7", "@us love this", Some(("20", "1"))),
            // A NUL, which Postgres refuses: the round stores the mention all the same.
            tweet("29", "8", "hello\u{0} @us", None),
            tweet("28", "1", "@us our own reply", Some(("20", "1")))],
        "includes": {"users": users()},
        "meta": {"newest_id": "30", "oldest_id": "28", "result_count": 3}});
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    config.billing_enabled = billing;
    config.ai.own_key = Some("sk-ant-test".into());
    config.ai.anthropic_url = base.clone();
    let mut x = X::new(Some(("app".into(), "secret".into()))).unwrap();
    x.api_url = base;
    config.x = x;
    let db = connect(&config).await.expect("database reachable");
    // Rows other runs left on would be read by this test's ticks, through this test's mock.
    db.execute_unprepared("UPDATE x_inbox SET enabled = false")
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
    // AI is off until a team turns it on; this team uses ours.
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO team_ai (team_id, source) VALUES ($1, 'ours')",
        vec![team.into()],
    ))
    .await
    .unwrap();
    let account = Uuid::now_v7();
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, access_token, \
         token_expires_at, meta) VALUES ($1, $2, 'x', '1', 'us', $3, now() + interval '2 hours', $4)",
        vec![
            account.into(),
            team.into(),
            state.cipher.encrypt(b"xtok").into(),
            json!({"scope": scope}).into(),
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
    async fn put(&self, body: Value) -> axum_test::TestResponse {
        let path = format!("/v1/connections/{}/x-inbox", self.account);
        self.s
            .put(&path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    async fn get(&self) -> Value {
        let path = format!("/v1/connections/{}/x-inbox", self.account);
        self.s
            .get(&path)
            .add_header("cookie", self.cookie.clone())
            .await
            .json()
    }
    async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }
    /// Makes the account due and runs one tick.
    async fn tick(&self) {
        self.sql(&format!("UPDATE x_inbox SET next_poll_at = now() - interval '1 minute' WHERE social_account_id = '{}'", self.account)).await;
        x_inbox::tick(&self.state).await.unwrap();
    }
    async fn items(&self) -> Vec<(String, String, Option<String>)> {
        let rows = self
            .db
            .query_all_raw(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT kind, remote_id, parent_remote_id FROM inbox_items WHERE social_account_id = '{}' ORDER BY remote_id", self.account),
            ))
            .await
            .unwrap();
        rows.iter()
            .map(|r| {
                (
                    r.try_get("", "kind").unwrap(),
                    r.try_get("", "remote_id").unwrap(),
                    r.try_get("", "parent_remote_id").unwrap(),
                )
            })
            .collect()
    }
    /// (mentions_since_id, errors) of the account's row.
    async fn row(&self) -> (String, i32) {
        let sql = format!(
            "SELECT mentions_since_id, errors FROM x_inbox WHERE social_account_id = '{}'",
            self.account
        );
        let r = self
            .db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap();
        (
            r.try_get("", "mentions_since_id").unwrap(),
            r.try_get("", "errors").unwrap(),
        )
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
    async fn post(&self, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .post(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    async fn credits(&self) -> i64 {
        app::services::billing::balance(&self.db, self.team, app::services::billing::Kind::X)
            .await
            .unwrap()
    }
}

#[tokio::test]
#[serial]
async fn off_by_default_and_checked_when_set() {
    let e = env(OLD, false).await;
    let got = e.get().await;
    assert_eq!(got["enabled"], false);
    assert_eq!(got["poll_minutes"], 60);
    assert_eq!(got["budget_usd"], 2.0);
    assert_eq!(
        got["can_read_dms"], false,
        "an account connected before the inbox scopes"
    );
    // Nothing is read while it is off.
    x_inbox::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.count(), 0);
    for (bad, code) in [
        (json!({"poll_minutes": 5}), "invalid_poll"),
        (json!({"poll_minutes": 2000}), "invalid_poll"),
        (json!({"budget_usd": 0.01}), "invalid_budget"),
        (json!({"budget_usd": 5000}), "invalid_budget"),
        (json!({"read_dms": true}), "reconnect_for_dms"),
    ] {
        let res = e.put(bad).await;
        assert_eq!(res.status_code(), 422);
        assert_eq!(res.json::<Value>()["error"], code);
    }
    let res = e
        .put(json!({"enabled": true, "poll_minutes": 30, "budget_usd": 1.5}))
        .await;
    assert_eq!(res.status_code(), 200);
    let got = res.json::<Value>();
    assert_eq!(
        (
            got["enabled"].clone(),
            got["poll_minutes"].clone(),
            got["budget_usd"].clone()
        ),
        (json!(true), json!(30), json!(1.5))
    );
    // The estimate is shown before anything is spent.
    assert_eq!(got["estimate"]["per_mention_usd"], 0.015);
    assert_eq!(got["spent_usd"], 0.0);
    // A reconnect-flagged account cannot be switched on.
    let other = env(ALL, false).await;
    other
        .sql(&format!(
            "UPDATE social_accounts SET meta = meta || '{{\"reconnect\": true}}' WHERE id = '{}'",
            other.account
        ))
        .await;
    assert_eq!(other.put(json!({"enabled": true})).await.status_code(), 409);
    // Strangers see nothing.
    let stranger = env(ALL, false).await;
    let path = format!("/v1/connections/{}/x-inbox", e.account);
    let res = stranger
        .s
        .get(&path)
        .add_header("cookie", stranger.cookie.clone())
        .await;
    assert_eq!(res.status_code(), 404);
}

#[tokio::test]
#[serial]
async fn the_poll_stores_what_is_new_counts_its_cost_and_uses_the_cursor() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    // A reply to our post is a comment, any other post that mentions us a mention; our own is skipped.
    assert_eq!(
        e.items().await,
        vec![
            ("mention".to_owned(), "29".to_owned(), None),
            ("comment".to_owned(), "30".to_owned(), Some("20".to_owned())),
        ]
    );
    let first = e.mock.seen("GET", "/2/users/1/mentions");
    assert_eq!(first.len(), 1);
    assert!(
        first[0].0.contains("start_time=") && !first[0].0.contains("since_id"),
        "{}",
        first[0].0
    );
    // 3 posts and 3 users: 3 * 5000 + 3 * 10000 millionths of a dollar.
    let got = e.get().await;
    assert_eq!(got["spent_usd"], 0.045);
    assert!(got["last_read_at"].is_string());
    // The next poll asks only for what is after the newest post, and costs nothing when none is.
    e.tick().await;
    let second = e.mock.seen("GET", "/2/users/1/mentions");
    assert_eq!(second.len(), 2);
    assert!(second[1].0.contains("since_id=30"), "{}", second[1].0);
    assert_eq!(e.get().await["spent_usd"], 0.045);
    assert_eq!(e.items().await.len(), 2, "nothing stored twice");
    // Not due yet: no call at all.
    let calls = e.mock.count();
    x_inbox::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.count(), calls);
}

#[tokio::test]
#[serial]
async fn a_reply_to_our_reply_that_mentions_us_is_a_comment_under_it() {
    let e = env(ALL, false).await;
    // A person answers our own reply (28) and @s us: that is what the mentions timeline gives.
    *e.mock.mentions.lock().unwrap() = json!({
        "data": [tweet("31", "8", "@us agreed", Some(("28", "1")))],
        "includes": {"users": users()},
        "meta": {"newest_id": "31", "oldest_id": "31", "result_count": 1}});
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    assert_eq!(
        e.items().await,
        vec![("comment".to_owned(), "31".to_owned(), Some("28".to_owned()))]
    );
}

#[tokio::test]
#[serial]
async fn a_used_up_budget_stops_the_poll() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true, "budget_usd": 0.1}))
        .await
        .assert_status_ok();
    e.sql(&format!(
        "UPDATE x_inbox SET spent_micros = 90000 WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.tick().await;
    assert_eq!(e.mock.count(), 0, "no call is made without room for it");
    let got = e.get().await;
    assert_eq!(got["paused"], "budget");
    assert!(got["message"].as_str().unwrap().contains("budget"));
    // Raising the budget lets it go on; a new month would too.
    e.put(json!({"budget_usd": 1})).await.assert_status_ok();
    assert_eq!(e.get().await["paused"], Value::Null);
    e.tick().await;
    assert_eq!(e.mock.seen("GET", "/2/users/1/mentions").len(), 1);
}

#[tokio::test]
#[serial]
async fn no_credits_stops_the_poll_and_nothing_retries_it() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.mock.mode.store(1, Ordering::SeqCst);
    e.tick().await;
    assert_eq!(e.mock.count(), 1);
    let got = e.get().await;
    assert_eq!(got["paused"], "credits");
    assert!(
        got["message"]
            .as_str()
            .unwrap()
            .contains("out of API credits"),
        "{got}"
    );
    // However many rounds pass, X is not asked again until a person resumes.
    for _ in 0..3 {
        e.tick().await;
    }
    assert_eq!(e.mock.count(), 1);
    e.mock.mode.store(0, Ordering::SeqCst);
    let res = e
        .post(
            &format!("/v1/connections/{}/x-inbox/resume", e.account),
            json!({}),
        )
        .await;
    assert_eq!(res.status_code(), 200);
    assert_eq!(res.json::<Value>()["paused"], Value::Null);
    e.tick().await;
    assert_eq!(e.mock.count(), 2);
    assert_eq!(e.items().await.len(), 2);
    // The usage cap pauses the same way.
    e.mock.mode.store(2, Ordering::SeqCst);
    e.sql(&format!(
        "UPDATE x_inbox SET mentions_since_id = NULL WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.tick().await;
    assert_eq!(e.get().await["paused"], "usage_capped");
}

#[tokio::test]
#[serial]
async fn other_failures_wait_for_the_interval_and_five_in_a_row_pause() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.mock.mode.store(4, Ordering::SeqCst);
    // A failing GET: the mock only fails writes in mode 4, so use the missing route instead.
    *e.mock.mentions.lock().unwrap() = Value::Null;
    e.sql(&format!(
        "UPDATE social_accounts SET external_id = '55' WHERE id = '{}'",
        e.account
    ))
    .await;
    for _ in 0..5 {
        e.tick().await;
    }
    let got = e.get().await;
    assert_eq!(got["paused"], "errors", "{got}");
    assert_eq!(e.mock.count(), 5, "one call a round, never more");
    // Still paused an hour later; after two hours it reads once by itself, and a read that
    // still fails ends the pause again at once.
    let aged = |hours: i32| {
        format!(
            "UPDATE x_inbox SET updated_at = now() - interval '{hours} hours' \
             WHERE social_account_id = '{}'",
            e.account
        )
    };
    e.sql(&aged(1)).await;
    e.tick().await;
    assert_eq!(e.mock.count(), 5);
    e.sql(&aged(3)).await;
    e.tick().await;
    assert_eq!(e.mock.count(), 6, "one read after the wait");
    assert_eq!(e.get().await["paused"], "errors");
    e.tick().await;
    assert_eq!(e.mock.count(), 6, "and a new wait");
    // The provider is back: the next resume reads on, with no click.
    *e.mock.mentions.lock().unwrap() = json!({"data": [], "meta": {"result_count": 0}});
    e.sql(&format!(
        "UPDATE social_accounts SET external_id = '1' WHERE id = '{}'",
        e.account
    ))
    .await;
    e.sql(&aged(3)).await;
    e.tick().await;
    let got = e.get().await;
    assert_eq!(got["paused"], Value::Null, "{got}");
    // A pause for credits or the budget is not undone by the clock.
    e.sql(&format!(
        "UPDATE x_inbox SET paused_reason = 'budget', updated_at = now() - interval '9 hours' \
         WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.tick().await;
    assert_eq!(e.get().await["paused"], "budget");
}

fn recent(minutes: i64) -> String {
    (Utc::now() - Duration::minutes(minutes)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[tokio::test]
#[serial]
async fn dms_are_read_with_a_probe_and_only_new_ones_are_paged() {
    let e = env(ALL, false).await;
    *e.mock.dms.lock().unwrap() = json!({
        "data": [
            {"id": "502", "event_type": "MessageCreate", "text": "hi there", "sender_id": "7",
             "dm_conversation_id": "7-1", "created_at": recent(5)},
            {"id": "501", "event_type": "MessageCreate", "text": "our reply", "sender_id": "1",
             "dm_conversation_id": "7-1", "created_at": recent(6)}],
        "includes": {"users": users()}, "meta": {"result_count": 2}});
    e.put(json!({"enabled": true, "read_dms": true}))
        .await
        .assert_status_ok();
    e.tick().await;
    let items = e.items().await;
    assert!(
        items.contains(&("dm".to_owned(), "502".to_owned(), None)),
        "{items:?}"
    );
    assert!(
        !items.iter().any(|i| i.1 == "501"),
        "our own message is not an item"
    );
    // A probe of one, then a page.
    assert_eq!(e.mock.seen("GET", "/2/dm_events").len(), 2);
    // Next round: the probe shows nothing new, so no page is read.
    e.tick().await;
    assert_eq!(e.mock.seen("GET", "/2/dm_events").len(), 3);
    let got = e.get().await;
    assert_eq!(got["can_read_dms"], true);
}

#[tokio::test]
#[serial]
async fn replies_dms_and_actions_go_out_once_and_say_why_when_refused() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    let comment = e.item("30").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{comment}/reply"),
            json!({"text": "thanks!"}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let sent = e.mock.seen("POST", "/2/tweets");
    assert_eq!(sent[0].1["reply"]["in_reply_to_tweet_id"], "30");
    assert_eq!(sent[0].1["text"], "thanks!");
    // Too long for a reply.
    let long = "a".repeat(300);
    let res = e
        .post(
            &format!("/v1/inbox-items/{comment}/reply"),
            json!({"text": long}),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    // Like, repost, hide.
    for (action, method, path) in [
        ("like", "POST", "/2/users/1/likes"),
        ("repost", "POST", "/2/users/1/retweets"),
        ("hide", "PUT", "/2/tweets/30/hidden"),
    ] {
        let res = e
            .post(
                &format!("/v1/inbox-items/{comment}/x-action"),
                json!({"action": action}),
            )
            .await;
        assert_eq!(res.status_code(), 204, "{action}");
        assert_eq!(e.mock.seen(method, path).len(), 1, "{action}");
    }
    // Hiding is for replies to our posts, not mentions.
    let mention = e.item("29").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{mention}/x-action"),
            json!({"action": "hide"}),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "not_repliable");
    // A DM goes to the conversation; X refusing a closed inbox is `dm_not_allowed`.
    e.sql(&format!("INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, remote_id, convo_id, author_id, text, received_at, state) VALUES (gen_random_uuid(), '{}', '{}', 'x', 'dm', '777', '7-1', '7', 'hello', now(), 'open')", e.team, e.account)).await;
    let dm = e.item("777").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{dm}/reply"),
            json!({"text": "hi"}),
        )
        .await;
    assert_eq!(res.status_code(), 201);
    assert_eq!(
        e.mock
            .seen("POST", "/2/dm_conversations/7-1/messages")
            .len(),
        1
    );
    e.mock.mode.store(3, Ordering::SeqCst);
    let res = e
        .post(
            &format!("/v1/inbox-items/{dm}/reply"),
            json!({"text": "hi"}),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "dm_not_allowed");
    // A server error says nothing about the message: it may have gone out.
    e.mock.mode.store(6, Ordering::SeqCst);
    let res = e
        .post(
            &format!("/v1/inbox-items/{dm}/reply"),
            json!({"text": "hi"}),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    let said = res.json::<Value>();
    assert_eq!(said["error"], "send_unsure", "{said}");
    let why = said["message"].as_str().unwrap();
    assert!(why.contains("It may have been sent"), "{why}");
    assert!(!why.contains("may have posted"), "said once: {why}");
}

#[tokio::test]
#[serial]
async fn an_account_without_the_scopes_is_told_to_reconnect() {
    let e = env(OLD, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    let comment = e.item("30").await;
    // Mentions need no new scope.
    assert_eq!(e.items().await.len(), 2);
    let res = e
        .post(
            &format!("/v1/inbox-items/{comment}/x-action"),
            json!({"action": "like"}),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "x_reconnect_required");
    e.sql(&format!("INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, remote_id, convo_id, author_id, text, received_at, state) VALUES (gen_random_uuid(), '{}', '{}', 'x', 'dm', '778', '7-1', '7', 'hello', now(), 'open')", e.team, e.account)).await;
    let dm = e.item("778").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{dm}/reply"),
            json!({"text": "hi"}),
        )
        .await;
    assert_eq!(res.json::<Value>()["error"], "x_reconnect_required");
    assert_eq!(
        e.mock
            .seen("POST", "/2/dm_conversations/7-1/messages")
            .len(),
        0
    );
}

#[tokio::test]
#[serial]
async fn with_billing_replies_and_reads_spend_team_credits() {
    let e = env(ALL, true).await;
    app::services::billing::grant(
        &e.db,
        e.team,
        app::services::billing::Kind::X,
        3,
        "test",
        Some("g"),
    )
    .await
    .unwrap();
    e.put(json!({"enabled": true})).await.assert_status_ok();
    // Billing on without a live plan: nothing is read.
    e.tick().await;
    assert_eq!(e.mock.count(), 0);
    e.sql(&format!("INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, remote_id, parent_remote_id, author_id, text, received_at, state) VALUES (gen_random_uuid(), '{}', '{}', 'x', 'comment', '31', '20', '7', 'hey', now(), 'open')", e.team, e.account)).await;
    let item = e.item("31").await;
    let path = format!("/v1/inbox-items/{item}/reply");
    assert_eq!(
        e.post(&path, json!({"text": "one"})).await.status_code(),
        201
    );
    assert_eq!(e.credits().await, 2);
    // A refusal gives the credit back.
    e.mock.mode.store(3, Ordering::SeqCst);
    assert_eq!(
        e.post(&path, json!({"text": "two"})).await.status_code(),
        422
    );
    assert_eq!(e.credits().await, 2);
    // A server error may have posted it: the credit is kept.
    e.mock.mode.store(6, Ordering::SeqCst);
    assert_eq!(
        e.post(&path, json!({"text": "two"})).await.status_code(),
        422
    );
    assert_eq!(e.credits().await, 1);
    e.mock.mode.store(0, Ordering::SeqCst);
    assert_eq!(
        e.post(&path, json!({"text": "three"})).await.status_code(),
        201
    );
    assert_eq!(e.credits().await, 0);
    // None left: refused before X is asked.
    let calls = e.mock.count();
    let res = e.post(&path, json!({"text": "four"})).await;
    assert_eq!(res.status_code(), 422);
    assert!(res.json::<Value>()["message"]
        .as_str()
        .unwrap()
        .contains("credit"));
    assert_eq!(e.mock.count(), calls);
}

#[tokio::test]
#[serial]
async fn a_failure_on_a_later_page_keeps_what_was_read_and_does_not_move_the_cursor() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.sql(&format!(
        "UPDATE x_inbox SET mentions_since_id = '10' WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.mock.paged.store(true, Ordering::SeqCst);
    e.tick().await;
    // The first page's posts are stored and paid for, the cursor stays where it was.
    assert_eq!(e.items().await.len(), 2);
    assert_eq!(e.mock.seen("GET", "/2/users/1/mentions").len(), 2);
    let row = e.row().await;
    assert_eq!(row.0, "10");
    assert_eq!(
        row.1, 0,
        "a rate limit waits, it is not counted as a failure"
    );
    assert!(e.get().await["last_error"]
        .as_str()
        .unwrap()
        .contains("rate limit"));
    assert!(e.get().await["spent_usd"].as_f64().unwrap() > 0.0);
    // The next round reads the same range again and adds nothing twice.
    e.tick().await;
    assert_eq!(e.items().await.len(), 2);
}

#[tokio::test]
#[serial]
async fn a_first_read_asks_for_no_more_than_the_budget_covers() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true, "budget_usd": 0.1}))
        .await
        .assert_status_ok();
    e.tick().await;
    let first = e.mock.seen("GET", "/2/users/1/mentions");
    assert!(first[0].0.contains("max_results=6&"), "{}", first[0].0);
    let got = e.get().await;
    assert!(got["spent_usd"].as_f64().unwrap() <= 0.1, "{got}");
}

#[tokio::test]
#[serial]
async fn the_dm_probe_is_paid_once_a_day_not_every_poll() {
    let e = env(ALL, false).await;
    *e.mock.dms.lock().unwrap() = json!({
        "data": [{"id": "502", "event_type": "MessageCreate", "text": "hi", "sender_id": "7",
                  "dm_conversation_id": "7-1", "created_at": recent(5)}],
        "includes": {"users": users()}, "meta": {"result_count": 1}});
    e.put(json!({"enabled": true, "read_dms": true}))
        .await
        .assert_status_ok();
    e.tick().await;
    let first = e.get().await["spent_usd"].as_f64().unwrap();
    let calls = e.mock.seen("GET", "/2/dm_events").len();
    for _ in 0..4 {
        e.tick().await;
    }
    // Four more polls found nothing new and cost nothing: X bills the same event once a day.
    assert_eq!(e.get().await["spent_usd"].as_f64().unwrap(), first);
    assert_eq!(e.mock.seen("GET", "/2/dm_events").len(), calls + 4);
}

#[tokio::test]
#[serial]
async fn a_read_refused_over_a_scope_is_an_error_not_a_reconnect_flag() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.mock.mode.store(7, Ordering::SeqCst);
    e.tick().await;
    // The account keeps publishing: only a dead token marks it.
    let sql = format!(
        "SELECT meta->>'reconnect' AS r FROM social_accounts WHERE id = '{}'",
        e.account
    );
    let flagged =
        e.db.query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(flagged.try_get::<Option<String>>("", "r").unwrap(), None);
    let got = e.get().await;
    assert_eq!(got["paused"], Value::Null);
    assert!(
        got["last_error"].as_str().unwrap().contains("permission"),
        "{got}"
    );
}

#[tokio::test]
#[serial]
async fn a_renewed_token_keeps_the_granted_scopes() {
    let e = env(ALL, false).await;
    // An account whose token ended: renewing it asks X, which answers without a scope.
    let sealed = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        e.state.cipher.encrypt(b"r1"),
    );
    e.sql(&format!(
        "UPDATE social_accounts SET token_expires_at = now() - interval '1 minute', \
         meta = meta || jsonb_build_object('refresh_token', '{sealed}', 'x_post', false) \
         WHERE id = '{}'",
        e.account
    ))
    .await;
    let account = entities::account(&e.db, e.account).await;
    let token = app::http::handlers::x::fresh_token(&e.state, &account)
        .await
        .unwrap();
    assert_eq!(token, "renewed");
    let sql = format!(
        "SELECT meta->>'scope' AS s FROM social_accounts WHERE id = '{}'",
        e.account
    );
    let r =
        e.db.query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(r.try_get::<String>("", "s").unwrap(), ALL);
    assert_eq!(meta_of(&e).await["x_post"], false);
}

async fn meta_of(e: &Env) -> Value {
    let r =
        e.db.query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "SELECT meta FROM social_accounts WHERE id = '{}'",
                e.account
            ),
        ))
        .await
        .unwrap()
        .unwrap();
    r.try_get("", "meta").unwrap()
}

#[tokio::test]
#[serial]
async fn posting_and_replying_are_switches_on_the_account() {
    let e = env(ALL, false).await;
    // An account connected before the switches does what it did.
    let got = e.get().await;
    assert_eq!(
        (got["post"].clone(), got["reply"].clone()),
        (json!(true), json!(true))
    );
    let res = e.put(json!({"post": false, "reply": false})).await;
    res.assert_status_ok();
    let got = e.get().await;
    assert_eq!(
        (got["post"].clone(), got["reply"].clone()),
        (json!(false), json!(false))
    );
    assert_eq!(got["enabled"], false);
    let list: Value = e
        .req(Method::GET, "/v1/connections", json!(null))
        .await
        .json();
    assert!(list.to_string().contains("\"posting_off\":true"), "{list}");

    // Nothing is posted: scheduling is refused and X is not called.
    let at = (Utc::now() + Duration::days(1)).to_rfc3339();
    let res = e
        .post(
            "/v1/posts",
            json!({"platform": "x", "body": "hi", "scheduled_at": at,
                "social_set_id": default_set(&e).await}),
        )
        .await;
    assert_eq!(res.status_code(), 422, "{}", res.text());
    assert_eq!(res.json::<Value>()["error"], "x_posting_off");

    // And nothing is answered.
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    let comment = e.item("30").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{comment}/reply"),
            json!({"text": "thanks!"}),
        )
        .await;
    assert_eq!(res.status_code(), 422, "{}", res.text());
    assert_eq!(res.json::<Value>()["error"], "x_reply_off");
    let res = e
        .post(
            &format!("/v1/inbox-items/{comment}/x-action"),
            json!({"action": "like"}),
        )
        .await;
    assert_eq!(
        res.json::<Value>()["error"],
        "x_reply_off",
        "{}",
        res.text()
    );
    assert!(e.mock.seen("POST", "/2/tweets").is_empty());
    assert!(e.mock.seen("POST", "/2/users/1/likes").is_empty());

    e.put(json!({"reply": true})).await.assert_status_ok();
    let res = e
        .post(
            &format!("/v1/inbox-items/{comment}/reply"),
            json!({"text": "thanks!"}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
}

async fn default_set(e: &Env) -> String {
    let sets: Value = e
        .req(Method::GET, "/v1/social-sets", json!(null))
        .await
        .json();
    let list = sets.as_array().or(sets["social_sets"].as_array()).unwrap();
    let id = list[0]["id"].as_str().unwrap().to_owned();
    e.sql(&format!(
        "INSERT INTO social_account_social_set (social_account_id, social_set_id) VALUES ('{}', '{id}') \
         ON CONFLICT DO NOTHING",
        e.account
    ))
    .await;
    id
}

// Automations on X: safety (pause switch, cool-down, caps, loop guard) with the mock X.

impl Env {
    async fn req(&self, method: Method, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .method(method, path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }

    /// A mention automation on this account that replies "thanks"; `extra` is merged in.
    async fn automation(&self, extra: Value) -> String {
        let mut body = json!({
            "name": "Thanks",
            "trigger": "mention_received",
            "conditions": {"account_ids": [self.account]},
            "actions": [{"type": "reply_publicly", "text": "thanks"}],
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        let res = self.req(Method::POST, "/v1/automations", body).await;
        assert_eq!(res.status_code(), 201, "{}", res.text());
        let id = res.json::<Value>()["id"].as_str().unwrap().to_owned();
        self.sql(&format!(
            "UPDATE automations SET activated_at = now() - interval '3 days' WHERE id = '{id}'; \
             UPDATE social_accounts SET created_at = now() - interval '3 days' WHERE id = '{}'",
            self.account
        ))
        .await;
        id
    }

    /// A mention from `author` arrives and the automations run over it.
    async fn arrive(&self, author: &str, text: &str) {
        self.arrive_as("mention", author, text).await;
    }

    /// An item of `kind` (`mention` or `comment`) from `author` arrives; its row id.
    async fn arrive_as(&self, kind: &str, author: &str, text: &str) -> Uuid {
        let remote = Utc::now().timestamp_nanos_opt().unwrap().to_string();
        self.sql(&format!(
            "INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, remote_id, \
             parent_remote_id, root_remote_id, author_id, author_name, text, received_at, state) \
             VALUES (gen_random_uuid(), '{}', '{}', 'x', '{kind}', '{remote}', '{remote}', \
             '{remote}', '{author}', 'Ann', '{text}', now() - interval '1 minute', 'open')",
            self.team, self.account
        ))
        .await;
        let row = self
            .db
            .query_one_raw(app::database::Statement::from_sql_and_values(
                app::database::DbBackend::Postgres,
                "SELECT * FROM inbox_items WHERE remote_id = $1",
                [remote.into()],
            ))
            .await
            .unwrap()
            .unwrap();
        let item = app::models::InboxItem::from_result(&row).unwrap();
        let account = entities::account(&self.db, self.account).await;
        app::services::automations::run(&self.state, &account, &item)
            .await
            .unwrap();
        item.id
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
}

fn who() -> String {
    format!("u{}", Uuid::now_v7().simple())
}

fn run(status: &str, reason: Option<&str>) -> (String, Option<String>) {
    (status.to_owned(), reason.map(str::to_owned))
}

/// A deploy starts no automation it could cut off: the item waits for the next instance's sweep.
#[tokio::test]
#[serial]
async fn an_item_that_comes_during_shutdown_is_left_for_the_next_instance() {
    use app::services::{automations, in_flight};
    let e = env(ALL, false).await;
    let id = e.automation(json!({})).await;
    in_flight::stop();
    let item = e.arrive_as("mention", &who(), "hello").await;
    in_flight::reopen();
    assert!(e.runs(&id).await.is_empty());
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 0);
    e.sql(&format!(
        "UPDATE inbox_items SET created_at = now() - interval '20 hours' WHERE id = '{item}'"
    ))
    .await;
    automations::sweep(&e.state).await.unwrap();
    assert_eq!(e.runs(&id).await, [run("sent", None)]);
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 1);
}

/// A new automation answers one person once in 10 minutes unless it says otherwise; 0 is "no
/// cool-down"; a save that names none keeps what the automation has.
#[tokio::test]
#[serial]
async fn a_new_automation_gets_a_ten_minute_cooldown_unless_told_otherwise() {
    let e = env(ALL, false).await;
    let read = |id: String| {
        let e = &e;
        async move {
            let res = e
                .req(Method::GET, &format!("/v1/automations/{id}"), json!(null))
                .await;
            res.json::<Value>()["cooldown_minutes"].clone()
        }
    };
    let made = e.automation(json!({})).await;
    assert_eq!(read(made.clone()).await, 10);
    let none = e.automation(json!({"cooldown_minutes": 0})).await;
    assert_eq!(read(none).await, Value::Null);
    let five = e.automation(json!({"cooldown_minutes": 5})).await;
    assert_eq!(read(five.clone()).await, 5);
    // null says "none" as well, so a client that sends back what it read can clear it.
    let null = e.automation(json!({"cooldown_minutes": null})).await;
    assert_eq!(read(null).await, Value::Null);
    let body = json!({"name": "Thanks", "trigger": "mention_received", "cooldown_minutes": null,
        "conditions": {"account_ids": [e.account]},
        "actions": [{"type": "reply_publicly", "text": "thanks"}]});
    let res = e
        .req(Method::PUT, &format!("/v1/automations/{five}"), body)
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["cooldown_minutes"], Value::Null);
    // A save without the field keeps the stored one (an old client cannot lift it by accident).
    let body = json!({"name": "Renamed", "trigger": "mention_received",
        "conditions": {"account_ids": [e.account]},
        "actions": [{"type": "reply_publicly", "text": "thanks"}]});
    let res = e
        .req(Method::PUT, &format!("/v1/automations/{made}"), body)
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["cooldown_minutes"], 10);
}

#[tokio::test]
#[serial]
async fn a_cooldown_a_daily_cap_and_the_pause_switch_hold_an_automation_back() {
    let e = env(ALL, false).await;
    // Out of range values are refused.
    for (bad, code) in [
        (json!({"cooldown_minutes": 20000}), "invalid_cooldown"),
        (json!({"daily_cap": 0}), "invalid_daily_cap"),
        (json!({"daily_cap": 501}), "invalid_daily_cap"),
    ] {
        let body = json!({"name": "x", "trigger": "mention_received",
            "actions": [{"type": "reply_publicly", "text": "t"}]});
        let mut body = body;
        body[bad.as_object().unwrap().keys().next().unwrap()] =
            bad.as_object().unwrap().values().next().unwrap().clone();
        let res = e.req(Method::POST, "/v1/automations", body).await;
        assert_eq!(res.status_code(), 422, "{bad}");
        assert_eq!(res.json::<Value>()["error"], code);
    }
    let id = e
        .automation(json!({"cooldown_minutes": 60, "daily_cap": 2}))
        .await;
    let (ann, bob, cy) = (who(), who(), who());
    e.arrive(&ann, "first").await;
    // The same person again within the hour: stored, not answered.
    e.arrive(&ann, "second").await;
    e.arrive(&bob, "hello").await;
    // The cap of two runs is used up: a third person is not answered either.
    e.arrive(&cy, "hello").await;
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 2);
    assert_eq!(
        e.runs(&id).await,
        vec![
            run("sent", None),
            run("skipped", Some("cooldown")),
            run("sent", None),
            run("skipped", Some("automation_cap")),
        ]
    );
    // Lifting both, then pausing the team: nothing goes out and the run log says why.
    let body = json!({"name": "Thanks", "trigger": "mention_received", "cooldown_minutes": 0,
        "conditions": {"account_ids": [e.account]},
        "actions": [{"type": "reply_publicly", "text": "thanks"}]});
    let res = e
        .req(Method::PUT, &format!("/v1/automations/{id}"), body)
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["cooldown_minutes"], Value::Null);
    let res = e
        .req(
            Method::PATCH,
            "/v1/team",
            json!({"automations_paused": true}),
        )
        .await;
    assert_eq!(res.json::<Value>()["automations_paused"], true);
    e.arrive(&who(), "hello").await;
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 2);
    // "Test this automation" says so too.
    let test = json!({"automation": {"name": "t", "trigger": "mention_received",
        "conditions": {"account_ids": [e.account]},
        "actions": [{"type": "reply_publicly", "text": "thanks"}]},
        "sample": {"account_id": e.account, "text": "hi"}});
    let res = e.req(Method::POST, "/v1/automations/test", test).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["blocks"], json!(["paused"]));
    let res = e
        .req(
            Method::PATCH,
            "/v1/team",
            json!({"automations_paused": false}),
        )
        .await;
    assert_eq!(res.json::<Value>()["automations_paused"], false);
    // A cap run counts only runs that did something: the skipped ones above never did.
    e.arrive(&who(), "hello").await;
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 3);
    let runs = e.runs(&id).await;
    assert_eq!(runs[4], run("skipped", Some("paused")));
    assert_eq!(runs[5], run("sent", None));
    // The run log counts the reasons.
    let got =
        e.s.get(&format!("/v1/automations/{id}"))
            .add_header("cookie", e.cookie.clone())
            .await
            .json::<Value>();
    let reasons = got["runs"]["reasons"].as_array().unwrap();
    for why in ["cooldown", "automation_cap", "paused"] {
        let hit = reasons.iter().find(|r| r["reason"] == why);
        assert_eq!(hit.map(|r| r["count"].clone()), Some(json!(1)), "{why}");
    }
}

#[tokio::test]
#[serial]
async fn nothing_answers_a_connected_account_of_this_or_another_team() {
    let e = env(ALL, false).await;
    let other = env(ALL, false).await;
    let (ours, theirs) = (who(), who());
    for (env, ext) in [(&e, &ours), (&other, &theirs)] {
        env.sql(&format!(
            "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, access_token, \
             meta) VALUES (gen_random_uuid(), '{}', 'x', '{ext}', 'h', ''::bytea, '{{}}')",
            env.team
        ))
        .await;
    }
    let id = e.automation(json!({})).await;
    e.arrive(&ours, "hi").await;
    e.arrive(&theirs, "hi").await;
    e.arrive(&who(), "hi").await;
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 1);
    assert_eq!(
        e.runs(&id).await,
        vec![
            run("skipped", Some("own_account")),
            run("skipped", Some("connected_account")),
            run("sent", None),
        ]
    );
}

#[tokio::test]
#[serial]
async fn a_pause_ends_waiting_flows_and_a_cooldown_holds_a_flow() {
    let e = env(ALL, false).await;
    let pause = |on: bool| e.req(Method::PATCH, "/v1/team", json!({"automations_paused": on}));
    // A flow that sent, waited and meets a pause ends there, as having run.
    let flow = e
        .automation(
            json!({"name": "Flow", "cooldown_minutes": 5, "actions": null,
            "steps": [{"type": "reply_publicly", "text": "one"}, {"type": "wait", "minutes": 1},
                      {"type": "reply_publicly", "text": "two"}]}),
        )
        .await;
    e.arrive(&who(), "hello").await;
    assert_eq!(e.runs(&flow).await, vec![run("waiting", None)]);
    pause(true).await;
    e.sql("UPDATE automation_runs SET resume_at = now() - interval '1 minute' WHERE status = 'waiting'")
        .await;
    app::services::automations::resume_due(&e.state, app::services::automations::ROUND)
        .await
        .unwrap();
    assert_eq!(
        e.runs(&flow).await,
        vec![run("skipped", Some("paused_waiting"))]
    );
    // The cool-down also holds a flow's second run for the same person.
    pause(false).await;
    let bob = who();
    e.arrive(&bob, "hello").await;
    e.arrive(&bob, "hello").await;
    let runs = e.runs(&flow).await;
    assert_eq!(
        runs[1..],
        [run("waiting", None), run("skipped", Some("cooldown"))]
    );
}

#[tokio::test]
#[serial]
async fn conditions_on_questions_language_and_first_mentions() {
    let e = env(ALL, false).await;
    let id = e
        .automation(
            json!({"conditions": {"account_ids": [e.account], "question": true,
            "languages": ["en"], "first_per_author": true}}),
        )
        .await;
    let (ann, bob, cy) = (who(), who(), who());
    let hello = "Hello there, I would like to know where I can buy your new product";
    // A question mark needs no AI call.
    e.arrive(&ann, &format!("{hello}?")).await;
    assert_eq!(e.mock.seen("POST", "/v1/messages").len(), 0);
    // Without one the model judges: "no" does not run it, "yes" does.
    *e.mock.ai.lock().unwrap() = "No".into();
    e.arrive(&bob, hello).await;
    assert_eq!(e.mock.seen("POST", "/v1/messages").len(), 1);
    *e.mock.ai.lock().unwrap() = "yes".into();
    e.arrive(&cy, hello).await;
    // Another language never gets that far, and costs no call.
    e.arrive(&who(), "আমি আপনার নতুন পণ্যটি কোথায় কিনতে পারি তা জানতে চাই?")
        .await;
    assert_eq!(e.mock.seen("POST", "/v1/messages").len(), 2);
    // Bob was judged "no", so no run exists for him and a later question is his first.
    e.arrive(&bob, &format!("{hello}?")).await;
    // Ann's second mention is not her first.
    e.arrive(&ann, &format!("{hello} again?")).await;
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 3);
    assert_eq!(e.runs(&id).await.len(), 4);
    // A model that dresses its answer ("No.") is still understood.
    *e.mock.ai.lock().unwrap() = "No.".into();
    e.arrive(&who(), hello).await;
    assert_eq!(
        e.runs(&id).await.last().unwrap(),
        &run("skipped", Some("no_question"))
    );
    // A model that fails or answers something else ends the run `skipped: ai_failed`.
    *e.mock.ai.lock().unwrap() = "maybe".into();
    e.arrive(&who(), hello).await;
    assert_eq!(
        e.runs(&id).await.last().unwrap(),
        &run("skipped", Some("ai_failed"))
    );
}

#[tokio::test]
#[serial]
async fn weekdays_hours_and_their_checks() {
    let e = env(ALL, false).await;
    for (bad, why) in [
        (json!({"zone": "Mars/Base"}), "unknown zone"),
        (json!({"zone": "UTC", "from_hour": 9}), "one hour only"),
        (
            json!({"zone": "UTC", "from_hour": 9, "to_hour": 9}),
            "empty window",
        ),
        (json!({"zone": "UTC", "weekdays": [7]}), "no such day"),
        (json!({"zone": "UTC"}), "no rule at all"),
    ] {
        let body = json!({"name": "x", "trigger": "mention_received",
            "conditions": {"when": bad},
            "actions": [{"type": "reply_publicly", "text": "t"}]});
        let res = e.req(Method::POST, "/v1/automations", body).await;
        assert_eq!(res.status_code(), 422, "{why}");
        assert_eq!(res.json::<Value>()["error"], "invalid_conditions", "{why}");
    }
    for (bad, trigger) in [
        (json!({"question": true}), "new_follower"),
        (json!({"languages": ["en"]}), "button_clicked"),
        (json!({"languages": ["xx"]}), "mention_received"),
        (json!({"languages": ["en", "en"]}), "mention_received"),
    ] {
        let body = json!({"name": "x", "trigger": trigger, "conditions": bad,
            "actions": [{"type": "send_dm", "text": "t"}]});
        let res = e.req(Method::POST, "/v1/automations", body).await;
        assert_eq!(res.status_code(), 422, "{bad}");
    }
    // 2026-11-23 is a Monday: office hours on weekdays, in Dhaka (UTC+6).
    let office =
        json!({"zone": "Asia/Dhaka", "weekdays": [0, 1, 2, 3, 4], "from_hour": 9, "to_hour": 17});
    let test = |at: &str| {
        let body = json!({"automation": {"name": "t", "trigger": "mention_received",
            "conditions": {"account_ids": [e.account], "when": office},
            "actions": [{"type": "reply_publicly", "text": "thanks"}]},
            "sample": {"account_id": e.account, "text": "hi", "at": at}});
        e.req(Method::POST, "/v1/automations/test", body)
    };
    let res = test("2026-11-23T05:00:00Z").await;
    assert_eq!(res.json::<Value>()["matched"], true, "11:00 in Dhaka");
    let res = test("2026-11-23T12:00:00Z").await;
    assert_eq!(res.json::<Value>()["mismatches"], json!(["outside_hours"]));
    let res = test("2026-11-22T05:00:00Z").await;
    assert_eq!(res.json::<Value>()["mismatches"], json!(["wrong_weekday"]));
    // An overnight window.
    let night = json!({"zone": "UTC", "from_hour": 22, "to_hour": 6});
    let body = |at: &str| {
        json!({"automation": {"name": "t", "trigger": "mention_received",
            "conditions": {"account_ids": [e.account], "when": night},
            "actions": [{"type": "reply_publicly", "text": "thanks"}]},
            "sample": {"account_id": e.account, "text": "hi", "at": at}})
    };
    for (at, matched) in [
        ("2026-11-23T23:00:00Z", true),
        ("2026-11-23T03:00:00Z", true),
        ("2026-11-23T12:00:00Z", false),
    ] {
        let res = e.req(Method::POST, "/v1/automations/test", body(at)).await;
        assert_eq!(res.json::<Value>()["matched"], matched, "{at}");
    }
}

#[tokio::test]
#[serial]
async fn a_question_is_paid_for_once_and_given_back_when_it_cannot_be_judged() {
    let e = env(ALL, true).await;
    e.sql(&format!("INSERT INTO subscriptions (team_id, plan_id, status) VALUES ('{}', 'automation', 'active')", e.team)).await;
    let id = e
        .automation(json!({"conditions": {"account_ids": [e.account], "question": true}}))
        .await;
    // The monthly allowance pays for the first judgment, whatever it says.
    let ledger = || async {
        let sql = format!("SELECT COALESCE(sum(amount), 0)::int AS n, count(*)::int AS rows FROM credit_ledger WHERE team_id = '{}' AND kind IN ('ai', 'ai_plan')", e.team);
        let r =
            e.db.query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
                .await
                .unwrap()
                .unwrap();
        (
            r.try_get::<i32>("", "n").unwrap(),
            r.try_get::<i32>("", "rows").unwrap(),
        )
    };
    let hello = "Hello there, I would like to know where I can buy your new product";
    *e.mock.ai.lock().unwrap() = "yes".into();
    e.arrive(&who(), hello).await;
    let (net, rows) = ledger().await;
    assert_eq!((net < 0, rows), (true, 1), "paid once");
    // An answer that is neither yes nor no is given back, and the run says so.
    let before = ledger().await.0;
    *e.mock.ai.lock().unwrap() = "perhaps".into();
    e.arrive(&who(), hello).await;
    assert_eq!(ledger().await, (before, 3), "paid, then given back");
    assert_eq!(
        e.runs(&id).await.last().unwrap(),
        &run("skipped", Some("ai_failed"))
    );
    // A question mark costs nothing.
    e.arrive(&who(), "Where can I buy this?").await;
    assert_eq!(ledger().await, (before, 3));
}

#[tokio::test]
#[serial]
async fn replies_are_held_to_280_or_25000_by_the_plan_of_the_account() {
    let e = env(ALL, false).await;
    let long = "a".repeat(300);
    let body = |text: &str| {
        json!({"name": "x", "trigger": "mention_received",
            "conditions": {"account_ids": [e.account]},
            "actions": [{"type": "reply_publicly", "text": text}]})
    };
    // Saved with a Bluesky-sized reply it is refused for X, a DM of that size is fine.
    let res = e.req(Method::POST, "/v1/automations", body(&long)).await;
    assert_eq!(
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone()
        ),
        (422, json!("invalid_text"))
    );
    let dm = json!({"name": "x", "trigger": "dm_received", "conditions": {"account_ids": [e.account]},
        "actions": [{"type": "send_dm", "text": "a".repeat(900)}]});
    assert_eq!(
        e.req(Method::POST, "/v1/automations", dm)
            .await
            .status_code(),
        201
    );
    // The name counts at its longest: 217 letters and {name} is over.
    let res = e
        .req(
            Method::POST,
            "/v1/automations",
            body(&format!("{{name}}{}", "a".repeat(217))),
        )
        .await;
    assert_eq!(res.status_code(), 422);
    // A paid X plan takes 25,000.
    e.sql(&format!(
        "UPDATE social_accounts SET meta = meta || '{{\"plan\": \"paid\"}}' WHERE id = '{}'",
        e.account
    ))
    .await;
    // (Bluesky's 300 still applies to the saved text: a reply that long is for the person writing it.)
    let res = e
        .req(Method::POST, "/v1/automations", body(&"a".repeat(290)))
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let item = e.arrive_as("comment", &who(), "hello").await;
    // A manual reply of 300 goes out on a paid plan and is refused on a free one.
    let res = e
        .post(
            &format!("/v1/inbox-items/{item}/reply"),
            json!({"text": long}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    e.sql(&format!(
        "UPDATE social_accounts SET meta = meta || '{{\"plan\": \"free\"}}' WHERE id = '{}'",
        e.account
    ))
    .await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{item}/reply"),
            json!({"text": long}),
        )
        .await;
    assert_eq!(res.status_code(), 422);
}

#[tokio::test]
#[serial]
async fn a_used_up_budget_or_no_credits_stop_automations_with_their_own_reason() {
    let e = env(ALL, true).await;
    e.sql(&format!("INSERT INTO subscriptions (team_id, plan_id, status) VALUES ('{}', 'automation', 'active')", e.team)).await;
    e.put(json!({"enabled": true, "budget_usd": 0.1}))
        .await
        .assert_status_ok();
    let id = e.automation(json!({})).await;
    // No credits: skipped with its own reason, nothing sent.
    e.arrive(&who(), "hello").await;
    assert_eq!(
        e.runs(&id).await,
        vec![run("skipped", Some("x_no_credits"))]
    );
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 0);
    // A credit pays for the send and the write counts against the account's budget.
    app::services::billing::grant(
        &e.db,
        e.team,
        app::services::billing::Kind::X,
        20,
        "test",
        Some("t1"),
    )
    .await
    .unwrap();
    e.arrive(&who(), "hello").await;
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 1);
    let spent = || async {
        let r =
            e.db.query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                format!(
                    "SELECT spent_micros FROM x_inbox WHERE social_account_id = '{}'",
                    e.account
                ),
            ))
            .await
            .unwrap()
            .unwrap();
        r.try_get::<i64>("", "spent_micros").unwrap()
    };
    assert_eq!(spent().await, 15_000);
    // Budget $0.10: five more writes would pass 0.075, the seventh does not fit.
    for _ in 0..4 {
        e.arrive(&who(), "hello").await;
    }
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 5);
    e.arrive(&who(), "hello").await;
    e.arrive(&who(), "hello").await;
    let runs = e.runs(&id).await;
    assert_eq!(
        runs.last().unwrap(),
        &run("skipped", Some("x_budget")),
        "{runs:?}"
    );
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 6);
    // A higher budget lets it go on; X saying the app has no credits stops it until resumed.
    e.put(json!({"enabled": true, "budget_usd": 5.0}))
        .await
        .assert_status_ok();
    e.sql(&format!(
        "UPDATE x_inbox SET paused_reason = 'credits' WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.arrive(&who(), "hello").await;
    assert_eq!(
        e.runs(&id).await.last().unwrap(),
        &run("skipped", Some("x_no_credits"))
    );
    e.post(
        &format!("/v1/connections/{}/x-inbox/resume", e.account),
        json!({}),
    )
    .await;
    e.arrive(&who(), "hello").await;
    assert_eq!(e.runs(&id).await.last().unwrap(), &run("sent", None));
}

#[tokio::test]
#[serial]
async fn the_test_shows_the_cost_a_refused_dm_and_its_fallback_and_the_estimate_matches() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    let automation = json!({"name": "t", "trigger": "comment_received",
        "conditions": {"account_ids": [e.account]},
        "actions": [{"type": "send_dm", "text": "hi {name}"}],
        "fallback_public_reply": "open your DMs"});
    let sample = |can_dm: bool| json!({"automation": automation, "sample": {"account_id": e.account, "text": "hello", "author_can_dm": can_dm}});
    let res = e
        .req(Method::POST, "/v1/automations/test", sample(true))
        .await;
    let out = res.json::<Value>();
    assert_eq!(out["steps"][0]["status"], "would_send");
    assert_eq!(out["cost"]["writes"], 1);
    assert_eq!(out["cost"]["total_usd"], 0.03);
    // They do not follow us and have DMs closed: X refuses, the fallback reply answers.
    let res = e
        .req(Method::POST, "/v1/automations/test", sample(false))
        .await;
    let out = res.json::<Value>();
    assert_eq!(
        (
            out["steps"][0]["status"].clone(),
            out["steps"][0]["reason"].clone()
        ),
        (json!("would_skip"), json!("dm_not_allowed"))
    );
    assert_eq!(out["steps"][1]["type"], "fallback_public_reply");
    assert_eq!(out["steps"][1]["status"], "would_send");
    assert_eq!(out["cost"]["writes"], 1);
    // The editor's estimate: a DM and a like are two writes.
    let est = json!({"name": "t", "trigger": "comment_received", "conditions": {"account_ids": [e.account]},
        "actions": [{"type": "send_dm", "text": "hi"}, {"type": "like_comment"}]});
    let res = e.req(Method::POST, "/v1/automations/estimate", est).await;
    let got = res.json::<Value>();
    assert_eq!(
        (
            got["x"].clone(),
            got["cost"]["writes"].clone(),
            got["cost"]["total_usd"].clone()
        ),
        (json!(true), json!(2), json!(0.045))
    );
    // No X account in scope: nothing to price.
    let none = json!({"name": "t", "trigger": "comment_received", "conditions": {"account_ids": [Uuid::now_v7()]},
        "actions": [{"type": "send_dm", "text": "hi"}]});
    let got = e
        .req(Method::POST, "/v1/automations/estimate", none)
        .await
        .json::<Value>();
    assert_eq!(got["x"], false);
}

#[tokio::test]
#[serial]
async fn x_likes_hides_and_reposts_for_an_automation_and_counts_each_write() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    let id = e
        .automation(json!({"trigger": "comment_received",
            "actions": [{"type": "like_comment"}, {"type": "hide_comment"}, {"type": "repost_comment"},
                        {"type": "reply_publicly", "text": "thanks"}]}))
        .await;
    e.arrive_as("comment", &who(), "hello").await;
    assert_eq!(e.runs(&id).await, vec![run("sent", None)]);
    assert_eq!(e.mock.seen("POST", "/2/users/1/likes").len(), 1);
    assert_eq!(e.mock.seen("POST", "/2/users/1/retweets").len(), 1);
    let hides = e
        .mock
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.0 == "PUT" && c.1.ends_with("/hidden"))
        .count();
    assert_eq!(hides, 1);
    // Four writes were counted against the account's budget.
    let r =
        e.db.query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "SELECT spent_micros FROM x_inbox WHERE social_account_id = '{}'",
                e.account
            ),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.try_get::<i64>("", "spent_micros").unwrap(), 60_000);
    // A mention has no reply to hide, but a like and a repost fit it.
    let body = |action: &str| json!({"name": "m", "trigger": "mention_received", "actions": [{"type": action}]});
    assert_eq!(
        e.req(Method::POST, "/v1/automations", body("hide_comment"))
            .await
            .status_code(),
        422
    );
    let mention = e
        .automation(json!({"name": "Mentions", "actions": [{"type": "repost_comment"}, {"type": "like_comment"}]}))
        .await;
    e.arrive(&who(), "hello").await;
    assert_eq!(e.runs(&mention).await, vec![run("sent", None)]);
    assert_eq!(e.mock.seen("POST", "/2/users/1/retweets").len(), 2);
    assert_eq!(e.mock.seen("POST", "/2/users/1/likes").len(), 2);
}

#[tokio::test]
#[serial]
async fn a_used_up_budget_stops_reactions_and_ai_before_they_cost_but_never_a_person() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true, "budget_usd": 0.1}))
        .await
        .assert_status_ok();
    e.sql(&format!(
        "UPDATE x_inbox SET spent_micros = 100000 WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    *e.mock.ai.lock().unwrap() = "Thanks for writing".into();
    let react = e
        .automation(json!({"name": "React", "trigger": "comment_received", "actions": [{"type": "like_comment"}, {"type": "repost_comment"}]}))
        .await;
    let ai = e
        .automation(json!({"name": "Ai", "trigger": "comment_received", "actions": [{"type": "ai_reply_publicly", "prompt": "Thank them"}]}))
        .await;
    let item = e.arrive_as("comment", &who(), "hello").await;
    // Nothing reached X and the model was never paid for.
    assert_eq!(
        e.mock.seen("POST", "/2/users/1/likes").len()
            + e.mock.seen("POST", "/2/users/1/retweets").len(),
        0
    );
    assert_eq!(e.mock.seen("POST", "/v1/messages").len(), 0);
    assert_eq!(e.runs(&react).await, vec![run("skipped", Some("x_budget"))]);
    assert_eq!(e.runs(&ai).await, vec![run("skipped", Some("x_budget"))]);
    // A person's own reply is never held back by it, and is counted.
    let res = e
        .post(
            &format!("/v1/inbox-items/{item}/reply"),
            json!({"text": "hi"}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let r =
        e.db.query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "SELECT spent_micros FROM x_inbox WHERE social_account_id = '{}'",
                e.account
            ),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.try_get::<i64>("", "spent_micros").unwrap(), 115_000);
    // A repost needs a post to repost: a DM trigger refuses it on save.
    let dm =
        json!({"name": "x", "trigger": "dm_received", "actions": [{"type": "repost_comment"}]});
    assert_eq!(
        e.req(Method::POST, "/v1/automations", dm)
            .await
            .status_code(),
        422
    );
}

/// Each of the account's items: its id, whether it is answered, and whether it counts as
/// automated though no automation ran.
async fn marks(e: &Env) -> Vec<(String, bool, bool)> {
    let rows =
        e.db.query_all_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "SELECT remote_id, replied_at IS NOT NULL AS replied, \
                 automated_at = created_at AS old FROM inbox_items \
                 WHERE social_account_id = '{}' ORDER BY remote_id",
                e.account
            ),
        ))
        .await
        .unwrap();
    rows.iter()
        .map(|r| {
            (
                r.try_get("", "remote_id").unwrap(),
                r.try_get("", "replied").unwrap(),
                r.try_get::<Option<bool>>("", "old")
                    .unwrap()
                    .unwrap_or(false),
            )
        })
        .collect()
}

fn dm_event(id: &str, from: &str, convo: &str, minutes: i64) -> Value {
    json!({"id": id, "event_type": "MessageCreate", "text": "hi", "sender_id": from,
        "dm_conversation_id": convo, "created_at": recent(minutes)})
}

#[tokio::test]
#[serial]
async fn a_group_message_on_top_hides_no_private_one_and_a_reply_written_on_x_answers() {
    let e = env(ALL, false).await;
    *e.mock.mentions.lock().unwrap() = json!({"data": [], "meta": {"result_count": 0}});
    *e.mock.dms.lock().unwrap() = json!({
        "data": [
            dm_event("505", "8", "1846987139428634624", 1),
            dm_event("504", "8", "8-1", 2),
            dm_event("503", "1", "7-1", 3),
            dm_event("502", "7", "7-1", 4)],
        "includes": {"users": users()}, "meta": {"result_count": 4}});
    e.put(json!({"enabled": true, "read_dms": true}))
        .await
        .assert_status_ok();
    e.tick().await;
    let got = marks(&e).await;
    // What the account wrote on X (503) answers Ann's message; Bob's still waits.
    let seen: Vec<_> = got.iter().map(|m| (m.0.as_str(), m.1)).collect();
    assert_eq!(seen, [("502", true), ("504", false)]);
    // The group's message was the newest event: nothing new is read, and nothing paid, until
    // another comes.
    let spent = e.get().await["spent_usd"].clone();
    let calls = e.mock.seen("GET", "/2/dm_events").len();
    e.tick().await;
    assert_eq!(e.mock.seen("GET", "/2/dm_events").len(), calls + 1);
    assert_eq!(e.get().await["spent_usd"], spent);
}

#[tokio::test]
#[serial]
async fn a_budget_that_ends_part_way_does_not_pay_for_the_same_pages_again() {
    let e = env(ALL, false).await;
    // Room for the first page (3 posts and 3 users: $0.045), not for another of five.
    e.put(json!({"enabled": true, "budget_usd": 0.1}))
        .await
        .assert_status_ok();
    e.sql(&format!(
        "UPDATE x_inbox SET mentions_since_id = '10' WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.mock.paged.store(true, Ordering::SeqCst);
    e.tick().await;
    assert_eq!(e.mock.seen("GET", "/2/users/1/mentions").len(), 1);
    assert_eq!(e.items().await.len(), 2);
    let got = e.get().await;
    assert_eq!(got["paused"], "budget");
    assert!(got["last_error"].as_str().unwrap().contains("skipped"));
    assert_eq!(e.row().await.0, "30", "the next round starts after them");
}

#[tokio::test]
#[serial]
async fn history_is_never_answered_by_an_automation() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    // A first read: all of it is history.
    e.tick().await;
    assert!(marks(&e).await.iter().all(|m| m.2));
    // After a gap: what is over a day old is history too, what is new is not.
    let mut old = tweet("40", "7", "@us two days ago", None);
    old["created_at"] = json!(recent(2 * 24 * 60));
    *e.mock.mentions.lock().unwrap() = json!({
        "data": [tweet("41", "7", "@us now", None), old],
        "includes": {"users": users()},
        "meta": {"newest_id": "41", "oldest_id": "40", "result_count": 2}});
    e.mock.paged.store(true, Ordering::SeqCst);
    e.tick().await;
    let got: Vec<_> = marks(&e).await.split_off(2);
    let seen: Vec<_> = got.iter().map(|m| (m.0.as_str(), m.2)).collect();
    assert_eq!(seen, [("40", true), ("41", false)]);
}

/// Two clicks on Like at once are one call to X (it bills each), and no transaction stays open
/// while X answers.
#[tokio::test]
#[serial]
async fn a_double_click_is_one_call_and_holds_no_connection() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    let path = format!("/v1/inbox-items/{}/x-action", e.item("30").await);
    e.mock.mode.store(8, Ordering::SeqCst);
    let like = || e.post(&path, json!({"action": "like"}));
    let second = async {
        while e.mock.seen("POST", "/2/users/1/likes").is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let second = like().await;
        let row =
            e.db.query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT count(*) AS n FROM pg_stat_activity WHERE datname = current_database() \
                 AND state = 'idle in transaction'",
            ))
            .await
            .unwrap()
            .unwrap();
        e.mock.mode.store(0, Ordering::SeqCst);
        (second, row.try_get::<i64>("", "n").unwrap())
    };
    let (first, (second, open)) = tokio::join!(like(), second);
    assert_eq!(first.status_code(), 204, "{}", first.text());
    assert_eq!(second.status_code(), 409);
    assert_eq!(second.json::<Value>()["error"], "action_in_progress");
    assert_eq!(e.mock.seen("POST", "/2/users/1/likes").len(), 1);
    assert_eq!(open, 0, "a transaction was open during the call");
    // Free again.
    let res = like().await;
    assert_eq!(res.status_code(), 204, "{}", res.text());
}

impl Env {
    /// Waits until a like has reached X, where mode 8 keeps it.
    async fn until_liking(&self) {
        while self.mock.seen("POST", "/2/users/1/likes").is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// Runs the automations on an item that is there already.
    async fn automate(&self, item: Uuid) {
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT * FROM inbox_items WHERE id = $1",
            [item.into()],
        );
        let row = self.db.query_one_raw(stmt).await.unwrap().unwrap();
        let item = app::models::InboxItem::from_result(&row).unwrap();
        let account = entities::account(&self.db, self.account).await;
        app::services::automations::run(&self.state, &account, &item)
            .await
            .unwrap();
    }

    /// Lets X answer in a second: time enough for a call that no lock stops to reach it.
    async fn answers_soon(&self) {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        self.mock.mode.store(0, Ordering::SeqCst);
    }

    /// Seconds until the lock held on `item` runs out.
    async fn lock_left(&self, item: Uuid) -> f64 {
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT extract(epoch FROM until - now())::float8 AS n FROM inbox_action_locks \
             WHERE inbox_item_id = $1",
            [item.into()],
        );
        let row = self.db.query_one_raw(stmt).await.unwrap();
        row.expect("a lock is held").try_get("", "n").unwrap()
    }
}

/// X bills every like: an automation's and a person's at the same moment are one.
#[tokio::test]
#[serial]
async fn an_automation_and_a_click_at_the_same_moment_are_one_call() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    // Both came before the automation, which has not looked at them yet.
    let a = e.arrive_as("comment", &who(), "hello").await;
    let b = e.arrive_as("comment", &who(), "hello").await;
    let id = e
        .automation(json!({"trigger": "comment_received", "actions": [{"type": "like_comment"}]}))
        .await;
    let click = |item: Uuid| {
        let path = format!("/v1/inbox-items/{item}/x-action");
        let e = &e;
        async move { e.post(&path, json!({"action": "like"})).await }
    };

    // The automation is first: the click is told so.
    e.mock.mode.store(8, Ordering::SeqCst);
    let second = async {
        e.until_liking().await;
        tokio::join!(click(a), e.answers_soon()).0
    };
    let ((), clicked) = tokio::join!(e.automate(a), second);
    assert_eq!(e.mock.seen("POST", "/2/users/1/likes").len(), 1);
    assert_eq!(clicked.status_code(), 409, "{}", clicked.text());
    assert_eq!(clicked.json::<Value>()["error"], "action_in_progress");
    assert_eq!(e.runs(&id).await, vec![run("sent", None)]);

    // The click is first: the automation leaves the item alone, and says why.
    e.mock.calls.lock().unwrap().clear();
    e.mock.mode.store(8, Ordering::SeqCst);
    let second = async {
        e.until_liking().await;
        tokio::join!(e.automate(b), e.answers_soon());
    };
    let (clicked, ()) = tokio::join!(click(b), second);
    assert_eq!(clicked.status_code(), 204, "{}", clicked.text());
    assert_eq!(e.mock.seen("POST", "/2/users/1/likes").len(), 1);
    assert_eq!(
        e.runs(&id).await[1],
        run("skipped", Some("action_in_progress"))
    );
}

/// A lock outlives a call however long X takes, though it is short enough for a dead process.
#[tokio::test]
#[serial]
async fn an_action_on_x_keeps_its_lock_while_x_answers() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    let item = e.item("30").await;
    let path = format!("/v1/inbox-items/{item}/x-action");
    e.mock.mode.store(8, Ordering::SeqCst);
    let watch = async {
        e.until_liking().await;
        let before = e.lock_left(item).await;
        tokio::time::sleep(std::time::Duration::from_secs(21)).await;
        let after = e.lock_left(item).await;
        e.mock.mode.store(0, Ordering::SeqCst);
        (before, after)
    };
    let (_, (before, after)) = tokio::join!(e.post(&path, json!({"action": "like"})), watch);
    assert!(after > before - 5.0, "{before} s left, then {after} s");
}

/// A page that breaks off is not an empty page: the cursor stays, what it held comes at the next
/// read, and as X may bill it all the same, the most it could cost is counted.
#[tokio::test]
#[serial]
async fn a_page_of_mentions_that_breaks_off_is_read_again_and_counted() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.sql(&format!(
        "UPDATE x_inbox SET mentions_since_id = '10' WHERE social_account_id = '{}'",
        e.account
    ))
    .await;
    e.mock.paged.store(true, Ordering::SeqCst);
    *e.mock.older.lock().unwrap() = Some(json!({
        "data": [tweet("15", "8", "hello @us", None)],
        "includes": {"users": [{"id": "8", "username": "bob", "name": "Bob"}]},
        "meta": {"newest_id": "15", "oldest_id": "15", "result_count": 1}}));
    *e.mock.cut.lock().unwrap() = Some(|_, query| query.contains("pagination_token"));
    e.tick().await;
    assert_eq!(e.items().await.len(), 2, "the first page is kept");
    assert_eq!(e.row().await, ("10".to_owned(), 1));
    let asked = e.mock.seen("GET", "/2/users/1/mentions");
    assert_eq!(asked.len(), 2, "not asked again in the same round");
    let most: f64 = asked[1]
        .0
        .split('&')
        .find_map(|p| p.strip_prefix("max_results="))
        .unwrap()
        .parse()
        .unwrap();
    // 3 posts and 3 people of the first page, then a post and its author for each asked for.
    let spent = e.get().await["spent_usd"].as_f64().unwrap();
    assert!((spent - 0.045 - most * 0.015).abs() < 1e-9, "{spent}");
    // The same posts, asked for again the same day: X bills them once, so only what came counts.
    e.tick().await;
    let again = e.get().await["spent_usd"].as_f64().unwrap();
    assert!((again - spent - 0.045).abs() < 1e-9, "{again}");

    *e.mock.cut.lock().unwrap() = None;
    e.tick().await;
    assert!(e.items().await.iter().any(|i| i.1 == "15"));
    assert_eq!(e.row().await, ("30".to_owned(), 0));
}

#[tokio::test]
#[serial]
async fn a_page_of_dms_that_breaks_off_is_read_again() {
    let e = env(ALL, false).await;
    *e.mock.dms.lock().unwrap() = json!({
        "data": [dm_event("502", "7", "7-1", 5)],
        "includes": {"users": users()}, "meta": {"result_count": 1}});
    e.put(json!({"enabled": true, "read_dms": true}))
        .await
        .assert_status_ok();
    let dm = ("dm".to_owned(), "502".to_owned(), None);
    // First the probe, then the page after it.
    let cuts: [Cut; 2] = [
        |path, _| path == "/2/dm_events",
        |path, query| path == "/2/dm_events" && !query.starts_with("max_results=1&"),
    ];
    for cut in cuts {
        *e.mock.cut.lock().unwrap() = Some(cut);
        let before = e.get().await["spent_usd"].as_f64().unwrap();
        e.tick().await;
        assert!(!e.items().await.contains(&dm));
        assert!(e.get().await["spent_usd"].as_f64().unwrap() > before);
        assert!(e.get().await["last_error"].is_string());
    }
    *e.mock.cut.lock().unwrap() = None;
    e.tick().await;
    assert!(e.items().await.contains(&dm));
}

#[tokio::test]
#[serial]
async fn a_reply_whose_answer_breaks_off_may_be_out_and_is_not_sent_again() {
    let e = env(ALL, false).await;
    e.put(json!({"enabled": true})).await.assert_status_ok();
    e.tick().await;
    *e.mock.cut.lock().unwrap() = Some(|path, _| path == "/2/tweets");
    let path = format!("/v1/inbox-items/{}/reply", e.item("30").await);
    let res = e.post(&path, json!({"text": "thanks!"})).await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "send_unsure");
    e.tick().await;
    assert_eq!(e.mock.seen("POST", "/2/tweets").len(), 1);
}
