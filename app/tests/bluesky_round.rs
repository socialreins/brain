//! The Bluesky inbox round with an account whose comments are answered by an automation, against
//! a mock Bluesky: the answers hold up no other account's read, go out in the order the comments
//! were read, once each, and a shutdown between two of them loses none. Likes and other actions:
//! one at a time per item, with no database connection held while Bluesky answers. A process of
//! its own: one test stops automations for the whole process. Needs `DATABASE_URL` like the request tests.
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use app::database::{action_lock, ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use app::models::{Automation, InboxItem, SocialAccount};
use app::services::bluesky_actions::Action;
use app::services::{automation_effects, automations, in_flight, inbox};
use app::{config::Config, connect, state::AppState};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Utc;
use serde_json::{json, Value};
use serial_test::serial;
use uuid::Uuid;

#[derive(Default)]
struct Mock {
    /// The notifications each read of an account gives, by its DID, one entry a read.
    notes: Mutex<HashMap<String, VecDeque<Value>>>,
    /// Comments given so far: each is dated a second after the one before, over all reads.
    given: Mutex<i64>,
    /// An answer to (or a like of) this comment waits until it is taken out; `*` is all of them.
    hold: Mutex<Option<String>>,
    /// The comments answers and likes came in for, in the order they came.
    asked: Mutex<Vec<String>>,
}

/// The key of the comment an answer goes under, or a like is for.
fn under(body: &Value) -> String {
    let record = &body["record"];
    let uri = record["reply"]["parent"]["uri"].as_str();
    uri.or(record["subject"]["uri"].as_str())
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned()
}

async fn handler(
    State(m): State<Arc<Mock>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let answer = match uri.path().rsplit('.').next().unwrap() {
        "createSession" => {
            let did = body["identifier"].as_str().unwrap();
            let claims = json!({"sub": did, "exp": Utc::now().timestamp() + 3600});
            let jwt = format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims.to_string()));
            json!({"did": did, "handle": "us.test", "accessJwt": jwt, "refreshJwt": "r"})
        }
        "listNotifications" => {
            let token = headers["authorization"].to_str().unwrap();
            let claims = URL_SAFE_NO_PAD
                .decode(token.split('.').nth(1).unwrap())
                .unwrap();
            let claims: Value = serde_json::from_slice(&claims).unwrap();
            let mut notes = m.notes.lock().unwrap();
            let found = notes
                .get_mut(claims["sub"].as_str().unwrap())
                .and_then(VecDeque::pop_front);
            json!({"notifications": found.unwrap_or(json!([]))})
        }
        "listConvos" => json!({"convos": []}),
        "getAuthorFeed" => json!({"feed": []}),
        "getPosts" => {
            let asked = uri.query().unwrap_or_default().split('&');
            let posts = asked.filter_map(|q| q.strip_prefix("uris=")).map(|u| {
                let uri = u.replace("%3A", ":").replace("%2F", "/");
                json!({"uri": uri, "cid": "c", "record": {"text": "t"}, "viewer": {}})
            });
            json!({"posts": posts.collect::<Vec<_>>()})
        }
        "createRecord" => {
            let key = under(&body);
            m.asked.lock().unwrap().push(key.clone());
            let held = |hold: Option<&str>| hold == Some("*") || hold == Some(key.as_str());
            while held(m.hold.lock().unwrap().as_deref()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            json!({"uri": format!("at://did:plc:us/app.bsky.feed.post/re-{key}"), "cid": "c"})
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(answer).into_response()
}

struct Env {
    db: DatabaseConnection,
    state: AppState,
    mock: Arc<Mock>,
    team: Uuid,
    account: Uuid,
    did: String,
    router: Router,
}

/// A team whose automation answers every comment on its one Bluesky account, which is due.
async fn env() -> Env {
    env_with(None).await
}

/// `env` with a pool of `pool` connections.
async fn env_with(pool: Option<u32>) -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pds = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.bluesky.allow_insecure_pds = true;
    if let Some(n) = pool {
        config.database_max_connections = n;
    }
    let db = connect(&config).await.expect("database reachable");
    // Rows other runs left would be claimed too: out of this test's reach.
    db.execute_unprepared(
        "UPDATE social_accounts SET inbox_read_at = now() + interval '1 day' \
         WHERE provider = 'bluesky'",
    )
    .await
    .unwrap();
    let state = AppState::new(db.clone(), &config);
    // The application the models run in.
    let router = app::bootstrap::front_blocking(state.clone(), &config);
    let (team, account) = (Uuid::now_v7(), Uuid::now_v7());
    let digits = team.as_u128().to_string();
    let letter = |d: u8| (b'p' + d % 10) as char;
    let code: String = digits.bytes().rev().take(6).map(letter).collect();
    let did = format!("did:plc:{}", account.simple());
    db.execute_unprepared(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{team}', 't', '{code}')"
    ))
    .await
    .unwrap();
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, access_token, \
         meta, created_at) VALUES ($1, $2, 'bluesky', $3, 'us.test', $4, $5, \
         now() - interval '1 day')",
        vec![
            account.into(),
            team.into(),
            did.clone().into(),
            state.cipher.encrypt(b"password").into(),
            json!({ "pds": pds }).into(),
        ],
    ))
    .await
    .unwrap();
    db.execute_unprepared(&format!(
        "INSERT INTO automations (id, team_id, name, trigger, conditions, actions, activated_at) \
         VALUES (gen_random_uuid(), '{team}', 'Answer', 'comment_received', '{{}}', \
         '[{{\"type\": \"reply_publicly\", \"text\": \"Thanks\"}}]', now() - interval '1 day')"
    ))
    .await
    .unwrap();
    Env {
        db,
        state,
        mock,
        team,
        account,
        did,
        router,
    }
}

impl Env {
    /// The account's next read finds these comments, `keys` oldest first.
    fn comments(&self, keys: &[&str]) {
        let us = format!("at://{}/app.bsky.feed.post/ours", self.did);
        let start = Utc::now() - chrono::Duration::minutes(1);
        let mut given = self.mock.given.lock().unwrap();
        let notes = keys.iter().map(|key| {
            *given += 1;
            let at = start + chrono::Duration::seconds(*given);
            let ours = json!({"uri": us, "cid": "c"});
            json!({"uri": format!("at://did:plc:{key}/app.bsky.feed.post/{key}"), "cid": "c",
                "reason": "reply", "indexedAt": at.to_rfc3339(),
                "author": {"did": format!("did:plc:{key}"), "handle": format!("{key}.test")},
                "record": {"text": "price?", "reply": {"root": ours, "parent": ours}}})
        });
        let mut newest_first: Vec<Value> = notes.collect();
        newest_first.reverse();
        let mut all = self.mock.notes.lock().unwrap();
        let reads = all.entry(self.did.clone()).or_default();
        reads.push_back(newest_first.into());
    }

    /// Makes the account due and runs a round; how long it took.
    async fn round(&self) -> Duration {
        self.sql(&format!(
            "UPDATE social_accounts SET inbox_read_at = NULL WHERE id = '{}'",
            self.account
        ))
        .await;
        let started = Instant::now();
        inbox::tick(&self.state).await.unwrap();
        started.elapsed()
    }

    fn hold(&self, key: Option<&str>) {
        *self.mock.hold.lock().unwrap() = key.map(str::to_owned);
    }

    fn asked(&self) -> Vec<String> {
        self.mock.asked.lock().unwrap().clone()
    }

    /// Waits until `n` answers came in, at most 5 seconds.
    async fn until_asked(&self, n: usize) {
        for _ in 0..500 {
            if self.asked().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{n} answers wanted, {:?} came", self.asked());
    }

    async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }

    async fn count(&self, sql: &str) -> i64 {
        let stmt = Statement::from_string(DbBackend::Postgres, sql.to_owned());
        let row = self.db.query_one_raw(stmt).await.unwrap().unwrap();
        row.try_get("", "n").unwrap()
    }

    /// The team's items whose automations are not done.
    async fn waiting(&self) -> i64 {
        self.count(&format!(
            "SELECT count(*) AS n FROM inbox_items WHERE team_id = '{}' AND automated_at IS NULL",
            self.team
        ))
        .await
    }

    async fn until_done(&self) {
        for _ in 0..500 {
            if self.waiting().await == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} items still wait", self.waiting().await);
    }
}

#[tokio::test]
#[serial]
async fn an_account_with_answers_to_send_holds_up_no_other_account() {
    let e = env().await;
    // More than one chunk, due after the busy account.
    e.sql(&format!(
        "INSERT INTO social_accounts (id, team_id, provider, external_id, access_token, \
         inbox_read_at) SELECT gen_random_uuid(), '{}', 'bluesky', 'other' || g, '\\x00', \
         now() - interval '1 hour' FROM generate_series(1, 60) g",
        e.team
    ))
    .await;
    e.comments(&["a", "b"]);
    e.hold(Some("a"));
    let took = e.round().await;
    e.until_asked(1).await;
    let read = e
        .count(&format!(
            "SELECT count(*) AS n FROM social_accounts WHERE team_id = '{}' \
             AND external_id LIKE 'other%' AND inbox_read_at > now() - interval '1 minute'",
            e.team
        ))
        .await;
    let sent = e.asked();
    e.hold(None);
    e.until_done().await;
    assert!(took < Duration::from_secs(5), "the round took {took:?}");
    assert_eq!(read, 60);
    assert_eq!(sent, ["a"], "the first answer was still on its way");
    assert_eq!(e.asked(), ["a", "b"]);
}

#[tokio::test]
#[serial]
async fn what_a_later_read_finds_is_answered_after_the_earlier_ones_and_once() {
    let e = env().await;
    e.comments(&["a", "b"]);
    e.comments(&["c", "d"]);
    e.hold(Some("a"));
    e.round().await;
    e.until_asked(1).await;
    e.round().await;
    // Long enough for the second read's work to have started, were it not behind the first.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let early = e.asked();
    e.hold(None);
    e.until_done().await;
    assert_eq!(early, ["a"]);
    assert_eq!(e.asked(), ["a", "b", "c", "d"]);
    // Nothing is left behind that would keep the next read waiting.
    e.comments(&["e"]);
    e.round().await;
    e.until_done().await;
    assert_eq!(e.asked(), ["a", "b", "c", "d", "e"]);
}

#[tokio::test]
#[serial]
async fn a_shutdown_between_two_answers_loses_none_and_doubles_none() {
    let e = env().await;
    e.comments(&["a", "b"]);
    e.comments(&["c"]);
    e.hold(Some("a"));
    e.round().await;
    e.until_asked(1).await;
    e.round().await;
    in_flight::stop();
    let limit = Duration::from_millis(200);
    let started = Instant::now();
    in_flight::drain(limit).await;
    let waited = started.elapsed();
    e.hold(None);
    in_flight::drain(Duration::from_secs(5)).await;
    // The rest passes by without a send, and stays unfinished.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (sent, left) = (e.asked(), e.waiting().await);
    in_flight::reopen();
    assert!(waited >= limit, "the answer in progress is waited for");
    assert_eq!(sent, ["a"]);
    assert_eq!(left, 2);
    // The next instance's sweep.
    e.sql(&format!(
        "UPDATE inbox_items SET created_at = now() - interval '5 minutes' WHERE team_id = '{}'",
        e.team
    ))
    .await;
    automations::sweep(&e.state).await.unwrap();
    assert_eq!(e.asked().len(), 3, "{:?}", e.asked());
    assert_eq!(e.waiting().await, 0);
    let mut all = e.asked();
    all.sort();
    assert_eq!(all, ["a", "b", "c"]);
}

impl Env {
    /// A comment with key `key`, stored and not looked at by any automation.
    async fn comment(&self, key: &str) -> Uuid {
        let id = Uuid::now_v7();
        self.sql(&format!(
            "INSERT INTO inbox_items (id, team_id, social_account_id, platform, kind, remote_id, \
             remote_cid, author_id, text, received_at, state, automated_at) VALUES ('{id}', '{}', \
             '{}', 'bluesky', 'comment', 'at://did:plc:{key}/app.bsky.feed.post/{key}', 'c', \
             'did:plc:{key}', 'hi', now(), 'open', now())",
            self.team, self.account
        ))
        .await;
        id
    }

    /// An automation likes `item`, in a task of its own: the result's status and reason.
    async fn automation_likes(&self, item: Uuid) -> tokio::task::JoinHandle<(String, String)> {
        let (item, account, a) = self
            .state
            .within(async {
                let team = self.team;
                (
                    InboxItem::of_team(team, item).await.unwrap().unwrap(),
                    SocialAccount::find(self.account).await.unwrap().unwrap(),
                    Automation::query()
                        .filter(Automation::team_id.eq(team))
                        .first()
                        .await
                        .unwrap()
                        .unwrap(),
                )
            })
            .await;
        let state = self.state.clone();
        tokio::spawn(async move {
            let what = ("like_comment", Action::Like);
            let done = automation_effects::bluesky(&state, &account, &item, &a, what).await;
            (done.status, done.reason.unwrap_or_default())
        })
    }

    /// A member of the team, signed in: their cookie.
    async fn member(&self) -> String {
        let (user, secret) = (Uuid::now_v7(), socialreins_core::token::new());
        let hash = socialreins_core::token::hash(&secret);
        self.sql(&format!(
            "INSERT INTO users (id, email, name, current_team_id) \
             VALUES ('{user}', '{user}@example.com', 'm', '{}'); \
             INSERT INTO team_user (team_id, user_id, role) VALUES ('{}', '{user}', 'member'); \
             INSERT INTO sessions (token_hash, user_id, expires_at) \
             VALUES ('{hash}', '{user}', now() + interval '1 hour')",
            self.team, self.team
        ))
        .await;
        format!("sr_session={secret}")
    }

    /// The person behind `cookie` likes `item`: the status and the error, if any.
    async fn click(&self, cookie: &str, item: Uuid) -> (u16, Value) {
        let res = axum_test::TestServer::new(self.router.clone())
            .post(&format!("/v1/inbox-items/{item}/actions"))
            .add_header("origin", "http://localhost:3000")
            .add_header("cookie", cookie.to_owned())
            .json(&json!({"action": "like", "confirm": true}))
            .await;
        (
            res.status_code().as_u16(),
            res.json::<Value>()["error"].clone(),
        )
    }
}

fn ended(status: &str, reason: &str) -> (String, String) {
    (status.to_owned(), reason.to_owned())
}

#[tokio::test]
#[serial]
async fn likes_that_wait_for_bluesky_leave_the_pool_to_the_others() {
    let e = env_with(Some(2)).await;
    let (a, b) = (e.comment("a").await, e.comment("b").await);
    e.hold(Some("*"));
    let likes = [e.automation_likes(a).await, e.automation_likes(b).await];
    e.until_asked(2).await;
    let started = Instant::now();
    let other = e.db.execute_unprepared("SELECT 1").await;
    let waited = started.elapsed();
    e.hold(None);
    for like in likes {
        assert_eq!(like.await.unwrap(), ended("done", ""));
    }
    assert!(other.is_ok(), "no connection was left: {other:?}");
    assert!(waited < Duration::from_secs(1), "waited {waited:?}");
}

#[tokio::test]
#[serial]
async fn one_like_of_an_item_at_a_time_whoever_does_it() {
    let e = env().await;
    let (cookie, item) = (e.member().await, e.comment("a").await);
    e.hold(Some("*"));
    let like = e.automation_likes(item).await;
    e.until_asked(1).await;
    let second = e.automation_likes(item).await.await.unwrap();
    let click = e.click(&cookie, item).await;
    // Another item is not held up by it.
    let other = e.comment("b").await;
    let other = e.automation_likes(other).await;
    e.until_asked(2).await;
    e.hold(None);
    assert_eq!(second, ended("skipped", "action_in_progress"));
    assert_eq!(click, (409, json!("action_in_progress")));
    assert_eq!(like.await.unwrap(), ended("done", ""));
    assert_eq!(other.await.unwrap(), ended("done", ""));
    assert_eq!(e.asked(), ["a", "b"]);
    // Once it is done the item is free again.
    assert_eq!(e.click(&cookie, item).await.0, 200);
}

#[tokio::test]
#[serial]
async fn a_like_cut_off_in_its_call_frees_the_item() {
    let e = env().await;
    let (cookie, item) = (e.member().await, e.comment("a").await);
    e.hold(Some("*"));
    let like = e.automation_likes(item).await;
    e.until_asked(1).await;
    like.abort();
    assert!(like.await.is_err());
    e.hold(None);
    let mut last = (0, Value::Null);
    for _ in 0..100 {
        last = e.click(&cookie, item).await;
        if last.0 == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("still held: {last:?}");
}

/// How long a click is refused after a process died in the middle: short for a button, long for a
/// reply, whose call may outlast a break of the database (a second one is a second message).
#[tokio::test]
#[serial]
async fn a_dead_process_holds_a_button_for_minutes_and_a_reply_for_longer() {
    let e = env().await;
    let item = e.answerable("a").await;
    let _like = action_lock::take(&e.db, item, Some("like")).await.unwrap();
    let _any = action_lock::take(&e.db, item, None).await.unwrap();
    let _reply = action_lock::take_reply(&e.db, item).await.unwrap();
    for (action, least, most) in [("like", 170, 180), ("any", 170, 180), ("reply", 590, 600)] {
        let held = format!(
            "SELECT count(*) AS n FROM inbox_action_locks WHERE inbox_item_id = '{item}' \
             AND action = '{action}' AND until - now() BETWEEN interval '{least} seconds' \
             AND interval '{most} seconds'"
        );
        assert_eq!(e.count(&held).await, 1, "{action}");
    }
}

#[tokio::test]
#[serial]
async fn what_a_dead_process_held_is_free_once_its_time_is_over() {
    let e = env().await;
    let (cookie, item) = (e.member().await, e.comment("a").await);
    e.sql(&format!(
        "INSERT INTO inbox_action_locks (inbox_item_id, action, holder, until) \
         VALUES ('{item}', 'like', gen_random_uuid(), now() + interval '1 minute')"
    ))
    .await;
    let early = e.click(&cookie, item).await;
    assert_eq!(early, (409, json!("action_in_progress")));
    e.sql("UPDATE inbox_action_locks SET until = now() - interval '1 second'")
        .await;
    assert_eq!(e.click(&cookie, item).await.0, 200);
    assert_eq!(e.asked(), ["a"]);
    let left =
        format!("SELECT count(*) AS n FROM inbox_action_locks WHERE inbox_item_id = '{item}'");
    assert_eq!(e.count(&left).await, 0, "the lock goes with the action");
}

impl Env {
    /// `comment`, in a thread, so it can be replied to.
    async fn answerable(&self, key: &str) -> Uuid {
        let id = self.comment(key).await;
        self.sql(&format!(
            "UPDATE inbox_items SET root_remote_id = 'at://did:plc:us/app.bsky.feed.post/ours', \
             root_remote_cid = 'c' WHERE id = '{id}'"
        ))
        .await;
        id
    }

    /// The person behind `cookie` replies to `item` on `route` (`reply` or `reply-jobs`), in a
    /// task of its own: the status and the body.
    fn replies(
        &self,
        cookie: &str,
        item: Uuid,
        route: &str,
    ) -> tokio::task::JoinHandle<(u16, Value)> {
        let (router, cookie) = (self.router.clone(), cookie.to_owned());
        let path = format!("/v1/inbox-items/{item}/{route}");
        tokio::spawn(async move {
            let res = axum_test::TestServer::new(router)
                .post(&path)
                .add_header("origin", "http://localhost:3000")
                .add_header("cookie", cookie)
                .json(&json!({"text": "Thanks"}))
                .await;
            (res.status_code().as_u16(), res.json::<Value>())
        })
    }

    /// The state and error of the item's last queued reply, once it ended.
    async fn job_of(&self, item: Uuid) -> (String, String) {
        for _ in 0..500 {
            let stmt = Statement::from_string(
                DbBackend::Postgres,
                format!(
                    "SELECT state, COALESCE(error, '') AS error FROM reply_jobs \
                     WHERE inbox_item_id = '{item}' AND finished_at IS NOT NULL \
                     ORDER BY created_at DESC LIMIT 1"
                ),
            );
            if let Some(r) = self.db.query_one_raw(stmt).await.unwrap() {
                return (
                    r.try_get("", "state").unwrap(),
                    r.try_get("", "error").unwrap(),
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the reply job never ended");
    }

    /// The next reply to `item` is not sent but warns that one may be up; the one after goes.
    async fn warns_once(&self, cookie: &str, item: Uuid) {
        let before = self.asked().len();
        let (status, said) = self.replies(cookie, item, "reply").await.unwrap();
        assert_eq!((status, &said["error"]), (422, &json!("send_unsure")));
        let words = said["message"].as_str().unwrap();
        assert!(words.contains("may have been sent"), "{words}");
        assert_eq!(self.asked().len(), before, "nothing went out");
        let (status, said) = self.replies(cookie, item, "reply").await.unwrap();
        assert_eq!(status, 201, "{said}");
        assert_eq!(self.asked().len(), before + 1);
    }
}

#[tokio::test]
#[serial]
async fn replies_that_wait_for_the_network_leave_the_pool_to_the_others() {
    let e = env_with(Some(2)).await;
    let cookie = e.member().await;
    let (a, b) = (e.answerable("a").await, e.answerable("b").await);
    e.hold(Some("*"));
    let replies = [
        e.replies(&cookie, a, "reply"),
        e.replies(&cookie, b, "reply"),
    ];
    e.until_asked(2).await;
    let started = Instant::now();
    let other = e.db.execute_unprepared("SELECT 1").await;
    let waited = started.elapsed();
    e.hold(None);
    for r in replies {
        assert_eq!(r.await.unwrap().0, 201);
    }
    assert!(other.is_ok(), "no connection was left: {other:?}");
    assert!(waited < Duration::from_secs(1), "waited {waited:?}");
}

#[tokio::test]
#[serial]
async fn one_reply_to_an_item_at_a_time_by_click_or_queue() {
    let e = env().await;
    let (cookie, item) = (e.member().await, e.answerable("a").await);
    e.hold(Some("*"));
    let first = e.replies(&cookie, item, "reply");
    e.until_asked(1).await;
    let (status, said) = e.replies(&cookie, item, "reply").await.unwrap();
    assert_eq!((status, &said["error"]), (409, &json!("reply_in_progress")));
    assert_eq!(e.replies(&cookie, item, "reply-jobs").await.unwrap().0, 202);
    let job = e.job_of(item).await;
    e.hold(None);
    assert_eq!(job, ended("failed", "reply_in_progress"));
    assert_eq!(first.await.unwrap().0, 201);
    assert_eq!(e.asked(), ["a"]);
    // Done and recorded: a second reply is the person's own wish.
    assert_eq!(e.replies(&cookie, item, "reply").await.unwrap().0, 201);
}

#[tokio::test]
#[serial]
async fn a_reply_waits_out_a_process_from_before_the_lock_table() {
    let e = env().await;
    let (cookie, item) = (e.member().await, e.answerable("a").await);
    let old = app::database::TransactionTrait::begin(&e.db).await.unwrap();
    let lock = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 1))",
        [item.to_string().into()],
    );
    old.execute_raw(lock).await.unwrap();
    let (status, said) = e.replies(&cookie, item, "reply").await.unwrap();
    old.commit().await.unwrap();
    assert_eq!((status, &said["error"]), (409, &json!("reply_in_progress")));
    assert!(e.asked().is_empty());
    assert_eq!(e.replies(&cookie, item, "reply").await.unwrap().0, 201);
}

#[tokio::test]
#[serial]
async fn after_a_dead_process_the_next_reply_warns_before_it_sends() {
    let e = env().await;
    let (cookie, item) = (e.member().await, e.answerable("a").await);
    let left = |until: &str| {
        format!(
            "INSERT INTO inbox_action_locks (inbox_item_id, action, holder, until) \
             VALUES ('{item}', 'reply', gen_random_uuid(), now() {until}) \
             ON CONFLICT (inbox_item_id, action) DO UPDATE SET until = excluded.until"
        )
    };
    e.sql(&left("+ interval '1 minute'")).await;
    let (status, said) = e.replies(&cookie, item, "reply").await.unwrap();
    assert_eq!((status, &said["error"]), (409, &json!("reply_in_progress")));
    e.sql(&left("- interval '1 second'")).await;
    e.warns_once(&cookie, item).await;
    // The queue says the same: `unsure`, which the page never offers a plain Retry for.
    e.sql(&left("- interval '1 second'")).await;
    assert_eq!(e.replies(&cookie, item, "reply-jobs").await.unwrap().0, 202);
    assert_eq!(e.job_of(item).await, ended("unsure", "send_unsure"));
    assert_eq!(e.asked().len(), 1);
}

#[tokio::test]
#[serial]
async fn a_reply_cut_off_in_its_call_is_not_sent_again_unasked() {
    let e = env().await;
    let (cookie, item) = (e.member().await, e.answerable("a").await);
    e.hold(Some("*"));
    // The router itself, so aborting the task drops the handler as a closed connection does.
    let request = axum::http::Request::post(format!("/v1/inbox-items/{item}/reply"))
        .header("origin", "http://localhost:3000")
        .header("cookie", &cookie)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            json!({"text": "Thanks"}).to_string(),
        ))
        .unwrap();
    let sending = tokio::spawn(tower::ServiceExt::oneshot(e.router.clone(), request));
    e.until_asked(1).await;
    sending.abort();
    assert!(sending.await.is_err());
    e.hold(None);
    // The lock is let go in the background.
    for _ in 0..100 {
        let held = format!(
            "SELECT count(*) AS n FROM inbox_action_locks \
             WHERE inbox_item_id = '{item}' AND until > now()"
        );
        if e.count(&held).await == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    e.warns_once(&cookie, item).await;
}

#[tokio::test]
#[serial]
async fn a_reply_that_went_out_but_was_not_recorded_is_not_sent_again_unasked() {
    let e = env().await;
    let (cookie, item) = (e.member().await, e.answerable("a").await);
    e.sql(&format!(
        "CREATE FUNCTION no_reply_row() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN IF NEW.inbox_item_id = '{item}' THEN RAISE 'no'; END IF; RETURN NEW; END $$; \
         CREATE TRIGGER no_reply_row BEFORE INSERT ON inbox_replies \
         FOR EACH ROW EXECUTE FUNCTION no_reply_row()"
    ))
    .await;
    let first = e.replies(&cookie, item, "reply").await;
    e.sql("DROP FUNCTION no_reply_row() CASCADE").await;
    assert_eq!(first.unwrap().0, 500);
    assert_eq!(e.asked(), ["a"]);
    e.warns_once(&cookie, item).await;
}

#[tokio::test]
#[serial]
async fn a_lock_does_not_run_out_while_its_call_goes_on() {
    let e = env().await;
    let item = e.answerable("a").await;
    let lock = action_lock::take_reply(&e.db, item).await.unwrap().unwrap();
    e.sql(&format!(
        "UPDATE inbox_action_locks SET until = now() + interval '1 second' \
         WHERE inbox_item_id = '{item}'"
    ))
    .await;
    let call = tokio::time::sleep(Duration::from_millis(1500));
    lock.during_every(Duration::from_millis(200), call).await;
    assert!(
        action_lock::take_reply(&e.db, item)
            .await
            .unwrap()
            .is_none(),
        "taken while the call went on"
    );
    lock.release().await;
    let next = action_lock::take_reply(&e.db, item).await.unwrap().unwrap();
    assert!(!next.cut_off());
    next.release().await;
}
