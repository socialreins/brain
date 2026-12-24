//! LinkedIn comments and automations against a mock LinkedIn (no real call). The capability is
//! off until LinkedIn approves the Community Management API and a Page holds its scopes: these
//! tests cover the states, the refusals, the poll, and LinkedIn's rules for members' comments:
//! nothing answers them by itself, their text goes after two days, and it is copied nowhere. Needs `DATABASE_URL` like
//! the request tests.
#[path = "support/entities.rs"]
mod entities;
#[path = "support/sql.rs"]
mod sql;
use std::sync::{Arc, Mutex};

use app::{config::Config, connect, state::AppState};

use app::services::connectors::{bluesky::InboxError, linkedin::LinkedIn};

use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait};
use app::services::linkedin_inbox;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri},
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
const ORG: &str = "urn:li:organization:99";
const POST: &str = "urn:li:share:7001";

#[derive(Default)]
struct Mock {
    /// (method, path, query, body)
    calls: Mutex<Vec<(String, String, String, Value)>>,
    comments: Mutex<Vec<Value>>,
    /// The replies LinkedIn lists under a comment, asked by the comment's own URN.
    replies: Mutex<Vec<Value>>,
    /// Refuses every reaction with 403.
    no_reactions: Mutex<bool>,
    /// A read of a path holding this answers 404.
    gone: Mutex<Option<String>>,
}

impl Mock {
    fn seen(&self, method: &str, prefix: &str) -> Vec<(String, Value)> {
        let calls = self.calls.lock().unwrap();
        let hit = calls
            .iter()
            .filter(|c| c.0 == method && c.1.starts_with(prefix));
        hit.map(|c| (c.1.clone() + "?" + &c.2, c.3.clone()))
            .collect()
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
        .push((method.to_string(), path.clone(), query, parsed));
    match (method.as_str(), path.as_str()) {
        ("GET", p)
            if m.gone
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|g| p.contains(g)) =>
        {
            StatusCode::NOT_FOUND.into_response()
        }
        ("GET", p) if p.contains("urn%3Ali%3Acomment") && p.ends_with("/comments") => {
            Json(json!({"elements": m.replies.lock().unwrap().clone()})).into_response()
        }
        ("GET", p) if p.ends_with("/comments") => {
            Json(json!({"elements": m.comments.lock().unwrap().clone()})).into_response()
        }
        ("POST", p) if p.ends_with("/comments") => {
            let mut h = HeaderMap::new();
            // The bare id, as LinkedIn's Comments API page shows it.
            h.insert("x-restli-id", HeaderValue::from_static("555"));
            (StatusCode::CREATED, h).into_response()
        }
        (_, p) if p.starts_with("/rest/reactions") && *m.no_reactions.lock().unwrap() => {
            StatusCode::FORBIDDEN.into_response()
        }
        ("POST", "/rest/reactions") => StatusCode::CREATED.into_response(),
        ("DELETE", p) if p.starts_with("/rest/reactions/") => {
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn ago(minutes: i64) -> i64 {
    (Utc::now() - Duration::minutes(minutes)).timestamp_millis()
}

fn comment(n: u32, actor: &str, text: &str, minutes: i64) -> Value {
    json!({"commentUrn": format!("urn:li:comment:(urn:li:activity:7001,{n})"),
        "actor": actor, "message": {"text": text}, "created": {"time": ago(minutes)}})
}

struct Env {
    s: TestServer,
    db: DatabaseConnection,
    state: AppState,
    cookie: String,
    mock: Arc<Mock>,
    account: Uuid,
}

async fn env(approved: bool, meta: Value) -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    let mut l = LinkedIn::new(Some(("app".into(), "secret".into()))).unwrap();
    l.api_url = base;
    l.community_api = approved;
    config.linkedin = l;
    let db = connect(&config).await.expect("database reachable");
    // Pages other runs left would be read by this test's ticks, through this test's mock.
    db.execute_unprepared(
        "UPDATE social_accounts SET meta = meta - 'organization' WHERE provider = 'linkedin'",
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
        "INSERT INTO social_accounts (id, team_id, provider, external_id, access_token, \
         token_expires_at, meta) VALUES ($1, $2, 'linkedin', '99', $3, now() + interval '30 days', $4)",
        vec![account.into(), team.into(), state.cipher.encrypt(b"litok").into(), meta.into()],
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

fn page() -> Value {
    json!({"organization": ORG,
        "scopes": ["r_organization_social_feed", "w_organization_social_feed"]})
}

impl Env {
    async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }
    async fn get(&self, path: &str) -> Value {
        self.s
            .get(path)
            .add_header("cookie", self.cookie.clone())
            .await
            .json()
    }
    async fn act_on(&self, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .post(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    /// A published post of the Page, whose comments are read.
    async fn published(&self) {
        self.published_as(POST).await;
    }
    async fn published_as(&self, urn: &str) {
        let (post, set) = (Uuid::now_v7(), Uuid::now_v7());
        self.sql(&format!(
            "INSERT INTO social_sets (id, team_id, name) SELECT '{set}', team_id, 'li-{set}' \
               FROM social_accounts WHERE id = '{a}'; \
             INSERT INTO posts (id, team_id, social_set_id, platform, status) \
               SELECT '{post}', team_id, '{set}', 'linkedin', 'published' FROM social_accounts WHERE id = '{a}'; \
             INSERT INTO post_targets (id, post_id, social_account_id, status, remote_id, published_at) \
               VALUES (gen_random_uuid(), '{post}', '{a}', 'published', '{urn}', now())",
            a = self.account
        ))
        .await;
    }
    async fn tick(&self) {
        self.sql(&format!(
            "UPDATE social_accounts SET meta = meta #- '{{linkedin_inbox,next_at}}' WHERE id = '{}'",
            self.account
        ))
        .await;
        linkedin_inbox::tick(&self.state).await.unwrap();
    }
    async fn items(&self) -> Vec<app::models::InboxItem> {
        self.db
            .query_all_raw(app::database::Statement::from_sql_and_values(
                app::database::DbBackend::Postgres,
                "SELECT * FROM inbox_items WHERE social_account_id = $1",
                [self.account.into()],
            ))
            .await
            .unwrap()
            .iter()
            .map(|r| app::models::InboxItem::from_result(r).unwrap())
            .collect()
    }
    /// `sql` (which names its team's table `i`) for this test's team.
    async fn count(&self, sql: &str) -> i64 {
        let sql = format!(
            "{sql} WHERE i.team_id = (SELECT team_id FROM social_accounts WHERE id = '{}')",
            self.account
        );
        self.db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "n")
            .unwrap()
    }
    async fn model(&self) -> app::models::SocialAccount {
        entities::account(&self.db, self.account).await
    }
    fn automation(&self, trigger: &str, actions: Value) -> Value {
        json!({"name": "Thanks", "trigger": trigger,
            "conditions": {"account_ids": [self.account]}, "actions": actions})
    }
}

#[tokio::test]
#[serial]
async fn without_approval_nothing_is_read_or_saved_and_the_test_says_why() {
    let e = env(false, page()).await;
    e.published().await;
    let got = e.get("/v1/automations/linkedin").await;
    assert_eq!(got["approved"], false);
    assert_eq!(got["accounts"][0]["status"], "linkedin_needs_approval");
    assert!(got["accounts"][0]["message"]
        .as_str()
        .unwrap()
        .contains("approval"));
    e.tick().await;
    assert_eq!(e.mock.count(), 0, "no LinkedIn call without the approval");
    let body = e.automation(
        "comment_received",
        json!([{"type": "reply_publicly", "text": "Thanks!"}]),
    );
    let res = e.act_on("/v1/automations", body.clone()).await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "linkedin_needs_approval");
    // Test this automation sends nothing and says what stops it.
    let test = json!({"automation": body,
        "sample": {"account_id": e.account, "text": "love it", "author_name": "Ann"}});
    let res = e.act_on("/v1/automations/test", test).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let out = res.json::<Value>();
    assert_eq!(out["blocks"], json!(["linkedin_needs_approval"]));
    assert_eq!(out["steps"][0]["text"], "Thanks!");
    assert_eq!(e.mock.count(), 0);
}

#[tokio::test]
#[serial]
async fn a_personal_profile_and_a_page_without_scopes_are_told_apart() {
    let e = env(true, json!({"scopes": ["w_member_social"]})).await;
    let status = |v: &Value| v["accounts"][0]["status"].clone();
    assert_eq!(
        status(&e.get("/v1/automations/linkedin").await),
        "linkedin_personal_profile"
    );
    let body = e.automation(
        "comment_received",
        json!([{"type": "reply_publicly", "text": "Hi"}]),
    );
    let res = e.act_on("/v1/automations", body.clone()).await;
    assert_eq!(res.json::<Value>()["error"], "linkedin_personal_profile");
    e.sql(&format!(
        "UPDATE social_accounts SET meta = '{}' WHERE id = '{}'",
        json!({"organization": ORG, "scopes": ["r_organization_social_feed"]}),
        e.account
    ))
    .await;
    assert_eq!(
        status(&e.get("/v1/automations/linkedin").await),
        "linkedin_needs_scope"
    );
    let res = e.act_on("/v1/automations", body.clone()).await;
    assert_eq!(res.json::<Value>()["error"], "linkedin_needs_scope");
    e.sql(&format!(
        "UPDATE social_accounts SET meta = '{}' WHERE id = '{}'",
        page(),
        e.account
    ))
    .await;
    // A Page that can read comments still runs no automation: LinkedIn's terms forbid it.
    assert_eq!(
        status(&e.get("/v1/automations/linkedin").await),
        "linkedin_no_automations"
    );
    let res = e.act_on("/v1/automations", body).await;
    assert_eq!(res.status_code(), 422, "{}", res.text());
    assert_eq!(res.json::<Value>()["error"], "linkedin_no_automations");
    // What LinkedIn never offers apps is refused with its own reasons.
    for (trigger, actions, why) in [
        (
            "dm_received",
            json!([{"type": "send_dm", "text": "hi"}]),
            "linkedin_unsupported_trigger",
        ),
        (
            "mention_received",
            json!([{"type": "reply_publicly", "text": "hi"}]),
            "linkedin_unsupported_trigger",
        ),
        (
            "comment_received",
            json!([{"type": "send_dm", "text": "hi"}]),
            "linkedin_no_dm",
        ),
        (
            "comment_received",
            json!([{"type": "hide_comment"}]),
            "linkedin_no_hide",
        ),
    ] {
        let res = e
            .act_on("/v1/automations", e.automation(trigger, actions))
            .await;
        assert_eq!(res.json::<Value>()["error"], why, "{trigger}");
    }
}

#[tokio::test]
#[serial]
async fn the_poll_stores_new_comments_and_no_automation_answers_them() {
    let e = env(true, page()).await;
    e.published().await;
    *e.mock.comments.lock().unwrap() = vec![
        comment(1, "urn:li:person:ann", "first!", 120),
        comment(2, ORG, "our own reply", 100),
    ];
    // An automation for every account of the team is saved, and leaves LinkedIn alone.
    let body = json!({"name": "Thanks", "trigger": "comment_received", "conditions": {},
        "actions": [{"type": "reply_publicly", "text": "Thanks {name}!"}, {"type": "like_comment"}]});
    let res = e.act_on("/v1/automations", body).await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let id = res.json::<Value>()["id"].as_str().unwrap().to_owned();
    e.tick().await;
    let items = e.items().await;
    assert_eq!(items.len(), 1, "the Page's own comment is not stored");
    assert_eq!(items[0].root_remote_id.as_deref(), Some(POST));
    assert_eq!(items[0].author_id, "ann");
    assert_eq!(
        e.mock
            .seen(
                "GET",
                "/rest/socialActions/urn%3Ali%3Ashare%3A7001/comments"
            )
            .len(),
        1
    );
    e.mock
        .comments
        .lock()
        .unwrap()
        .push(comment(3, "urn:li:person:bob", "great post", 0));
    e.tick().await;
    let items = e.items().await;
    assert_eq!(items.len(), 2);
    // Waiting for a person, and marked so the sweep never hands one to an automation.
    assert!(items
        .iter()
        .all(|i| i.state == "open" && i.automated_at.is_some()));
    // Handed over all the same, it is left alone.
    let account = e.model().await;
    for item in &items {
        app::services::automations::run(&e.state, &account, item)
            .await
            .unwrap();
    }
    assert!(e.mock.seen("POST", "").is_empty(), "nothing is sent");
    let runs = e.get(&format!("/v1/automations/{id}/runs")).await;
    assert!(!runs.to_string().contains("great post"), "{runs}");
    let ran = e
        .count("SELECT count(*) AS n FROM automation_runs r JOIN inbox_items i ON i.id = r.inbox_item_id")
        .await;
    assert_eq!(ran, 0);
    // Reading again within the interval does nothing.
    let before = e.mock.count();
    linkedin_inbox::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.count(), before);
}

#[tokio::test]
#[serial]
async fn a_members_comment_loses_its_text_within_two_days_and_a_read_does_not_bring_it_back() {
    let e = env(true, page()).await;
    e.published().await;
    *e.mock.comments.lock().unwrap() = vec![
        comment(1, "urn:li:person:ann", "old words", 5),
        comment(2, "urn:li:person:bob", "new words", 5),
    ];
    e.tick().await;
    // The words are shown to a person, and are not on the item itself: the database backup, which
    // is kept for weeks, leaves `inbox_texts` out.
    let shown = || async {
        let inboxes = e.get("/v1/inboxes").await;
        let all = inboxes[0]["id"].as_str().expect("the team's first inbox");
        let list = e.get(&format!("/v1/inboxes/{all}/items")).await;
        let mut t: Vec<_> = list["items"]
            .as_array()
            .unwrap_or_else(|| panic!("{list}"))
            .iter()
            .map(|i| {
                let s = |v: &Value| v.as_str().unwrap().to_owned();
                (s(&i["author"]["id"]), s(&i["text"]))
            })
            .collect();
        t.sort();
        t
    };
    let two = |ann: &str, bob: &str| {
        vec![
            ("ann".to_owned(), ann.to_owned()),
            ("bob".to_owned(), bob.to_owned()),
        ]
    };
    assert_eq!(shown().await, two("old words", "new words"));
    assert!(e.items().await.iter().all(|i| i.text.is_empty()));
    // A round that stopped between the two writes is made good by the next read.
    let kept = "DELETE FROM inbox_texts t USING inbox_items i WHERE i.id = t.item_id";
    e.sql(&format!("{kept} AND i.social_account_id = '{}'", e.account))
        .await;
    e.tick().await;
    assert_eq!(shown().await, two("old words", "new words"));

    for (who, hours) in [("ann", 47), ("bob", 40)] {
        e.sql(&format!(
            "WITH i AS (UPDATE inbox_items SET created_at = now() - interval '{hours} hours' \
             WHERE social_account_id = '{}' AND author_id = '{who}' RETURNING id, created_at) \
             UPDATE inbox_texts t SET created_at = i.created_at FROM i WHERE t.item_id = i.id",
            e.account
        ))
        .await;
    }
    linkedin_inbox::purge(&e.db).await.unwrap();
    assert_eq!(shown().await, two("", "new words"));
    // The comment is still on the post, so the next read meets it again.
    e.tick().await;
    assert_eq!(shown().await, two("", "new words"));
    // Its place on LinkedIn stays, so a person can open it there.
    assert!(e.items().await.iter().all(|i| i.permalink.is_some()));
}

#[test]
fn the_database_backup_leaves_the_words_out() {
    let job = include_str!("../../ops/backup/backup.sh");
    let dump = job.lines().find(|l| l.contains("pg_dump --format"));
    assert!(dump
        .unwrap()
        .contains("--exclude-table-data=public.inbox_texts"));
}

#[tokio::test]
#[serial]
async fn a_members_comment_is_copied_nowhere() {
    let e = env(true, page()).await;
    e.published().await;
    *e.mock.comments.lock().unwrap() = vec![comment(1, "urn:li:person:ann", "MEMBERWORDS", 5)];
    e.tick().await;
    let item = e.items().await.remove(0);
    // No contact: a commenter on LinkedIn is not somebody to tag, list or write to.
    assert_eq!(item.contact_id, None);
    assert_eq!(e.count("SELECT count(*) AS n FROM contacts i").await, 0);
    // Not to an AI provider, and not kept as a testimonial.
    let path = format!("/v1/inbox-items/{}/suggestions", item.id);
    let res = e.act_on(&path, json!({})).await;
    assert_eq!(res.status_code(), 422, "{}", res.text());
    assert_eq!(res.json::<Value>()["error"], "linkedin_no_ai");
    let res = e
        .act_on("/v1/testimonials", json!({"inbox_item_id": item.id}))
        .await;
    assert_eq!(res.status_code(), 422, "{}", res.text());
    assert_eq!(res.json::<Value>()["error"], "linkedin_no_testimonial");
    // Not in the account export.
    let res =
        e.s.post("/v1/account/export")
            .add_header("origin", WEB)
            .add_header("cookie", e.cookie.clone())
            .await;
    assert_eq!(res.status_code(), 200);
    assert!(!res.text().contains("MEMBERWORDS"));
    // Not in a mail or a Slack or Discord message.
    let quoted =
        e.db.query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "SELECT {} AS q FROM inbox_items i WHERE i.id = '{}'",
                app::mail::inbox_mail::QUOTED,
                item.id
            ),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<String>("", "q")
        .unwrap();
    assert!(!quoted.contains("MEMBERWORDS") && !quoted.is_empty());
    // Not in what a disconnect keeps.
    let account = e.model().await;
    let txn = e.db.begin().await.unwrap();
    app::services::account_archive::archive(&txn, &account).await;
    txn.commit().await.unwrap();
    assert_eq!(
        e.count("SELECT count(*) AS n FROM account_archives i")
            .await,
        0
    );
}

#[tokio::test]
#[serial]
async fn a_page_stops_at_its_daily_calls_and_a_profile_never_sends() {
    let e = env(true, page()).await;
    e.published().await;
    e.sql(&format!(
        "UPDATE social_accounts SET meta = meta || jsonb_build_object('linkedin_inbox', \
         jsonb_build_object('day', (now() AT TIME ZONE 'UTC')::date::text, 'calls', {})) WHERE id = '{}'",
        linkedin_inbox::READ_CALLS,
        e.account
    ))
    .await;
    e.tick().await;
    assert_eq!(e.mock.count(), 0, "the day's calls are spent");
    // A reply needs a ready Page: a personal profile gets a refusal and no call.
    *e.mock.comments.lock().unwrap() = vec![comment(1, "urn:li:person:ann", "hi", 5)];
    e.sql(&format!(
        "UPDATE social_accounts SET meta = meta #- '{{linkedin_inbox}}' WHERE id = '{}'",
        e.account
    ))
    .await;
    e.tick().await;
    let item = e.items().await.remove(0);
    e.sql(&format!(
        "UPDATE social_accounts SET meta = '{{}}' WHERE id = '{}'",
        e.account
    ))
    .await;
    let account = e.model().await;
    let sent = linkedin_inbox::send(&e.state, &account, &item, "hello").await;
    assert!(matches!(
        sent,
        Err(InboxError::Invalid("linkedin_personal_profile"))
    ));
    assert!(e.mock.seen("POST", "").is_empty());
}

#[tokio::test]
#[serial]
async fn a_post_that_cannot_be_read_does_not_stop_the_others() {
    let e = env(true, page()).await;
    e.published().await;
    e.published_as("urn:li:share:7002").await;
    *e.mock.gone.lock().unwrap() = Some("7001".into());
    *e.mock.comments.lock().unwrap() = vec![comment(1, "urn:li:person:ann", "hi", 5)];
    e.tick().await;
    assert_eq!(
        e.mock.seen("GET", "/rest/socialActions/").len(),
        2,
        "both posts were asked"
    );
    assert_eq!(e.items().await.len(), 1, "the readable post was read");
}

fn urn(n: u32) -> String {
    format!("urn:li:comment:(urn:li:activity:7001,{n})")
}

#[tokio::test]
#[serial]
async fn a_person_likes_a_comment_as_the_page_and_takes_it_back() {
    let e = env(true, page()).await;
    e.published().await;
    *e.mock.comments.lock().unwrap() = vec![comment(1, "urn:li:person:ann", "hi", 5)];
    e.tick().await;
    let id = e.items().await[0].id;
    let path = format!("/v1/inbox-items/{id}/moderate");
    let shown = e.get(&format!("/v1/inbox-items/{id}")).await;
    assert_eq!(shown["moderation"]["can"], json!(["like"]), "{shown}");

    let liked = e.act_on(&path, json!({"action": "like"})).await;
    assert_eq!(liked.status_code(), 200, "{}", liked.text());
    let liked = liked.json::<Value>();
    assert_eq!(liked["moderation"]["liked"], true);
    assert_eq!(liked["moderation"]["can"], json!(["unlike"]));
    assert_eq!(
        e.mock.seen("POST", "/rest/reactions"),
        vec![(
            "/rest/reactions?actor=urn%3Ali%3Aorganization%3A99".to_owned(),
            json!({"root": urn(1), "reactionType": "LIKE"})
        )]
    );

    let back = e.act_on(&path, json!({"action": "unlike"})).await;
    assert_eq!(back.status_code(), 200, "{}", back.text());
    assert_eq!(back.json::<Value>()["moderation"]["liked"], false);
    let gone = e.mock.seen("DELETE", "/rest/reactions/");
    assert_eq!(gone.len(), 1);
    assert_eq!(
        gone[0].0,
        "/rest/reactions/(actor:urn%3Ali%3Aorganization%3A99,\
         entity:urn%3Ali%3Acomment%3A%28urn%3Ali%3Aactivity%3A7001%2C1%29)?"
    );

    // Nothing else is offered or sent, and a refusal leaves the item as it was.
    let before = e.mock.count();
    for action in ["hide", "delete", "hold"] {
        let no = e.act_on(&path, json!({ "action": action })).await;
        assert_eq!(no.status_code(), 422, "{action}");
    }
    assert_eq!(e.mock.count(), before);
    *e.mock.no_reactions.lock().unwrap() = true;
    let no = e.act_on(&path, json!({"action": "like"})).await;
    assert_eq!(no.status_code(), 422, "{}", no.text());
    assert_ne!(e.items().await[0].moderation["liked"], true);
}

#[tokio::test]
#[serial]
async fn the_replies_under_a_comment_are_read_once_and_ours_shows_once() {
    let e = env(true, page()).await;
    e.published().await;
    let mut top = comment(1, "urn:li:person:ann", "hi", 50);
    top["commentsSummary"] = json!({"aggregatedTotalComments": 1});
    *e.mock.comments.lock().unwrap() = vec![top, comment(9, "urn:li:person:cat", "alone", 40)];
    let mut nested = comment(2, "urn:li:person:bob", "me too", 30);
    nested["parentComment"] = json!(urn(1));
    *e.mock.replies.lock().unwrap() = vec![nested];
    e.tick().await;
    let items = e.items().await;
    let bob = items.iter().find(|i| i.author_id == "bob").expect("read");
    assert_eq!(items.len(), 3);
    assert_eq!(bob.parent_remote_id, Some(urn(1)));
    assert_eq!(bob.root_remote_id.as_deref(), Some(POST));
    assert!(bob.automated_at.is_some(), "no automation takes it");
    let asked = || {
        e.mock
            .seen("GET", "/rest/socialActions/urn%3Ali%3Acomment")
            .len()
    };
    assert_eq!(asked(), 1, "only the comment that has replies is asked");
    e.tick().await;
    assert_eq!(asked(), 1, "nothing new under it");

    // An answer to a reply goes under the comment it belongs to, kept by the URN the list uses.
    let sent = linkedin_inbox::send(&e.state, &e.model().await, bob, "thanks").await;
    assert_eq!(sent.unwrap(), urn(555));
    let posts = e.mock.seen("POST", "/rest/socialActions/");
    assert_eq!(posts[0].1["parentComment"], urn(1));
    e.sql(&format!(
        "INSERT INTO inbox_replies (id, inbox_item_id, kind, text, remote_id) \
         VALUES (gen_random_uuid(), '{}', 'public', 'thanks', '{}')",
        bob.id,
        urn(555)
    ))
    .await;
    let mut ours = comment(555, ORG, "thanks", 1);
    ours["parentComment"] = json!(urn(1));
    e.mock.replies.lock().unwrap().push(ours);
    e.mock.comments.lock().unwrap()[0]["commentsSummary"] = json!({"aggregatedTotalComments": 3});
    e.tick().await;
    assert_eq!(asked(), 2);
    let replies = e
        .count("SELECT count(*) AS n FROM inbox_replies r JOIN inbox_items i ON i.id = r.inbox_item_id")
        .await;
    assert_eq!(replies, 1, "our own reply is not stored again");
}
