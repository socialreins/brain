//! Opening a Facebook or Instagram DM marks its conversation seen on Messenger or Instagram
//! (`sender_action=mark_seen`), so the person's phone stops showing it unread. Against a mock
//! Graph (no real call): one call for a conversation however many of its items are opened, none
//! for a comment or for a list, none for an account whose token lacks the permission (once a day),
//! a refusal never fails the read, and Instagram goes through its linked Page. Needs
//! `DATABASE_URL` like the request tests.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use axum_test::TestServer;
use chrono::{Duration as Wait, Utc};
use sea_orm::{
    ActiveValue::Set, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, Statement,
};
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_brain::{
    config::Config,
    connect, inbox,
    models::{magic_links, social_accounts},
    state::AppState,
};
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:8080";

/// What the mock answers a `mark_seen` call with.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Answer {
    #[default]
    Ok,
    /// A permission the account does not hold (Graph code 10).
    Denied,
    /// Meta's own failure.
    Server,
}

#[derive(Default)]
struct Mock {
    /// (method, path, body) of every call.
    calls: Mutex<Vec<(String, String, String)>>,
    answer: Mutex<Answer>,
}

impl Mock {
    fn seen(&self) -> Vec<(String, String, String)> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, body)| body.contains("sender_action=mark_seen"))
            .cloned()
            .collect()
    }
}

async fn handler(State(m): State<Arc<Mock>>, method: Method, uri: Uri, body: Bytes) -> Response {
    let body = String::from_utf8_lossy(&body).into_owned();
    m.calls
        .lock()
        .unwrap()
        .push((method.to_string(), uri.path().to_owned(), body.clone()));
    if !body.contains("sender_action=mark_seen") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match *m.answer.lock().unwrap() {
        Answer::Ok => Json(json!({"recipient_id": "777", "message_id": "mid.1"})).into_response(),
        Answer::Denied => {
            let body = json!({"error": {"message": "(#10) permission", "code": 10}});
            (StatusCode::FORBIDDEN, Json(body)).into_response()
        }
        Answer::Server => {
            let body = json!({"error": {"message": "please retry", "code": 2}});
            (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
        }
    }
}

struct Env {
    s: TestServer,
    db: DatabaseConnection,
    cookie: String,
    mock: Arc<Mock>,
    team: Uuid,
    /// A per-run id so a test's Page and accounts never meet another test's.
    run: String,
}

async fn env(answer: Answer) -> Env {
    let mock = Arc::new(Mock {
        answer: Mutex::new(answer),
        ..Default::default()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    config.meta.graph_url = base;
    let db = connect(&config).await.expect("database reachable");
    let state = AppState::new(db.clone(), &config);
    let s = TestServer::new(socialreins_brain_laravel::app::front_blocking(
        state.clone(),
        &config,
    ));
    let email = format!("{}@example.com", Uuid::now_v7());
    let secret = token::new();
    let b = token::new().into_bytes();
    let row = magic_links::ActiveModel {
        token_hash: Set(token::hash(&secret)),
        email: Set(email),
        expires_at: Set((Utc::now() + Wait::minutes(15)).fixed_offset()),
        ..Default::default()
    };
    magic_links::Entity::insert(row)
        .exec_without_returning(&db)
        .await
        .unwrap();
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
    let run = Uuid::now_v7().simple().to_string();
    // Graph ids are digits, so the mock Page is one too.
    let digits: String = run.chars().filter(char::is_ascii_digit).collect();
    let page = format!("101{}", &digits[..12]);
    for (provider, external, meta) in [
        ("facebook", page.clone(), json!({})),
        (
            "instagram",
            format!("1784{}", &digits[..12]),
            json!({"page_id": page}),
        ),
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
                external.into(),
                state.cipher.encrypt(b"tok").into(),
                meta.into(),
            ],
        ))
        .await
        .unwrap();
    }
    Env {
        s,
        db,
        cookie,
        mock,
        team,
        run,
    }
}

impl Env {
    async fn account(&self, provider: &str) -> social_accounts::Model {
        social_accounts::Entity::find()
            .all(&self.db)
            .await
            .unwrap()
            .into_iter()
            .find(|a| a.team_id == self.team && a.provider == provider)
            .unwrap()
    }

    /// Stores an item as a webhook would have.
    async fn item(&self, provider: &str, kind: &str, id: &str, author: &str) -> Uuid {
        let account = self.account(provider).await;
        let kind: &'static str = if kind == "dm" { "dm" } else { "comment" };
        let fresh = inbox::Fresh {
            kind,
            remote_id: format!("{}-{id}", self.run),
            remote_cid: None,
            parent: (kind == "comment").then(|| "101_9".to_owned()),
            root: if kind == "comment" {
                (Some("101_9".to_owned()), None)
            } else {
                (None, None)
            },
            convo_id: (kind == "dm").then(|| author.to_owned()),
            author: socialreins_brain::connectors::bluesky::Author {
                did: author.to_owned(),
                ..Default::default()
            },
            text: format!("{kind} {id}"),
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

    /// The reader's answer for one item.
    async fn shown(&self, item: Uuid) -> Value {
        self.s
            .get(&format!("/v1/inbox-items/{item}"))
            .add_header("cookie", self.cookie.clone())
            .await
            .json()
    }

    /// Waits for the background call the read makes, then answers how many there are.
    async fn seen_calls(&self, at_least: usize) -> usize {
        for _ in 0..100 {
            if self.mock.seen().len() >= at_least {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.mock.seen().len()
    }

    /// Gives a background call time to be made (or not).
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    async fn denied_recorded(&self, provider: &str) -> bool {
        let account = self.account(provider).await;
        for _ in 0..100 {
            let found: bool = self
                .db
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "SELECT EXISTS (SELECT 1 FROM rate_limit_hits WHERE bucket = $1) AS ok",
                    vec![format!("meta-seen-denied:{}", account.id).into()],
                ))
                .await
                .unwrap()
                .unwrap()
                .try_get("", "ok")
                .unwrap();
            if found {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }
}

#[tokio::test]
#[serial]
async fn one_call_for_a_conversation_however_many_items_open_and_none_from_a_list() {
    let e = env(Answer::Ok).await;
    let one = e.item("facebook", "dm", "m1", "777").await;
    let two = e.item("facebook", "dm", "m2", "777").await;
    let comment = e.item("facebook", "comment", "c1", "777").await;
    let shown = e.shown(one).await;
    assert_eq!(shown["text"], "dm m1", "{shown}");
    let shown = e.shown(two).await;
    assert_eq!(shown["text"], "dm m2", "{shown}");
    let calls = e.seen_calls(1).await;
    e.settle().await;
    assert_eq!(
        calls,
        1,
        "one call for the conversation: {:?}",
        e.mock.seen()
    );
    let (_, path, body) = e.mock.seen()[0].clone();
    assert!(path.ends_with("/messages"), "{path}");
    assert!(
        body.contains("recipient=%7B%22id%22%3A%22777%22%7D"),
        "{body}"
    );
    // A comment is never marked seen.
    let shown = e.shown(comment).await;
    assert_eq!(shown["text"], "comment c1", "{shown}");
    // Neither is anything a member only listed.
    let inboxes: Value =
        e.s.get("/v1/inboxes")
            .add_header("cookie", e.cookie.clone())
            .await
            .json();
    let all = inboxes[0]["id"].as_str().unwrap().to_owned();
    e.s.get(&format!("/v1/inboxes/{all}/items"))
        .add_header("cookie", e.cookie.clone())
        .await;
    e.settle().await;
    assert_eq!(e.mock.seen().len(), 1, "{:?}", e.mock.seen());
}

#[tokio::test]
#[serial]
async fn another_conversation_is_its_own_call_and_a_minute_holds_it() {
    let e = env(Answer::Ok).await;
    let one = e.item("facebook", "dm", "m1", "777").await;
    let other = e.item("facebook", "dm", "m2", "888").await;
    e.shown(one).await;
    assert_eq!(e.seen_calls(1).await, 1);
    e.shown(other).await;
    assert_eq!(e.seen_calls(2).await, 2, "{:?}", e.mock.seen());
    // Within the minute the same conversation makes no second call.
    e.shown(one).await;
    e.settle().await;
    assert_eq!(e.mock.seen().len(), 2, "{:?}", e.mock.seen());
}

#[tokio::test]
#[serial]
async fn instagram_marks_seen_through_its_linked_page() {
    let e = env(Answer::Ok).await;
    let item = e.item("instagram", "dm", "m1", "555").await;
    let shown = e.shown(item).await;
    assert_eq!(shown["text"], "dm m1", "{shown}");
    assert_eq!(e.seen_calls(1).await, 1);
    let (_, path, body) = e.mock.seen()[0].clone();
    let page = e.account("instagram").await.meta["page_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(path.ends_with(&format!("/{page}/messages")), "{path}");
    assert!(body.contains("%22555%22"), "{body}");
}

#[tokio::test]
#[serial]
async fn an_account_without_the_permission_is_tried_once_a_day() {
    let e = env(Answer::Denied).await;
    let one = e.item("facebook", "dm", "m1", "777").await;
    let other = e.item("facebook", "dm", "m2", "888").await;
    // The read answers normally though the call was refused.
    let shown = e.shown(one).await;
    assert_eq!(shown["text"], "dm m1", "{shown}");
    assert_eq!(e.seen_calls(1).await, 1);
    assert!(e.denied_recorded("facebook").await, "the denial is kept");
    // A different conversation, and no call: the account is left alone for the day.
    let shown = e.shown(other).await;
    assert_eq!(shown["text"], "dm m2", "{shown}");
    e.settle().await;
    assert_eq!(e.mock.seen().len(), 1, "{:?}", e.mock.seen());
}

#[tokio::test]
#[serial]
async fn a_meta_failure_is_logged_and_never_fails_the_read() {
    let e = env(Answer::Server).await;
    let item = e.item("facebook", "dm", "m1", "777").await;
    let shown = e.shown(item).await;
    assert_eq!(shown["text"], "dm m1", "{shown}");
    assert_eq!(e.seen_calls(1).await, 1);
    e.settle().await;
    // Nothing is kept: the next open is tried again (a minute on).
    let again = e.item("facebook", "dm", "m2", "888").await;
    let shown = e.shown(again).await;
    assert_eq!(shown["text"], "dm m2", "{shown}");
    assert_eq!(e.seen_calls(2).await, 2, "{:?}", e.mock.seen());
}
