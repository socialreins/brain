//! The Bluesky inbox round with an account whose comments are answered by an automation, against
//! a mock Bluesky: the answers hold up no other account's read, go out in the order the comments
//! were read, once each, and a shutdown between two of them loses none. A process of its own: one
//! test stops automations for the whole process. Needs `DATABASE_URL` like the request tests.
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use app::services::{automations, in_flight, inbox};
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
    /// An answer to this comment waits until it is taken out.
    hold: Mutex<Option<String>>,
    /// The comments answers came in for, in the order they came.
    asked: Mutex<Vec<String>>,
}

/// The key of the comment an answer goes under.
fn under(body: &Value) -> String {
    let uri = body["record"]["reply"]["parent"]["uri"].as_str();
    uri.unwrap_or_default()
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
            while m.hold.lock().unwrap().as_deref() == Some(key.as_str()) {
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
    _router: Router,
}

/// A team whose automation answers every comment on its one Bluesky account, which is due.
async fn env() -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pds = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.bluesky.allow_insecure_pds = true;
    let db = connect(&config).await.expect("database reachable");
    // Rows other runs left would be claimed too: out of this test's reach.
    db.execute_unprepared(
        "UPDATE social_accounts SET inbox_read_at = now() + interval '1 day' \
         WHERE provider = 'bluesky'",
    )
    .await
    .unwrap();
    let state = AppState::new(db.clone(), &config);
    // The application the models run in; the router itself is not used.
    let _router = app::bootstrap::front_blocking(state.clone(), &config);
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
        _router,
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
