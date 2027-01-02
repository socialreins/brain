//! A mock Graph API, a signed-in team with a Facebook Page, and helpers to feed items to the
//! automations engine and read back what it sent.
use std::sync::{
    atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    Arc, Mutex,
};

use app::{config::Config, connect, state::AppState};

use app::services::connectors::{bluesky::Author, meta::Meta};

use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use app::services::inbox::{self, Fresh};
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
use socialreins_core::token;
use uuid::Uuid;

pub const WEB: &str = "http://localhost:3000";

/// What the mock does with a POST: 0 takes it, 1 answers Meta's rate limit (613), 2 answers a
/// policy refusal (200), 3 answers "This person isn't available right now" (551), 4 answers a
/// server error, after which nobody knows whether it was taken.
#[derive(Default)]
pub struct Mock {
    pub mode: AtomicU8,
    /// Requests whose path or body holds one of these are not answered until it is taken out.
    pub hang: Mutex<Vec<String>>,
    /// POSTs whose body holds one of these are refused, as `mode` 2 does for all.
    pub refuse: Mutex<Vec<String>>,
    /// The POSTs that had to wait for `hang`.
    pub hung: AtomicUsize,
    /// (path, form body) of every POST taken, oldest first.
    pub posts: Mutex<Vec<(String, String)>>,
    /// The path of every GET, oldest first, and what a path answers (else not found).
    pub gets: Mutex<Vec<String>>,
    pub graph: Mutex<std::collections::HashMap<String, Value>>,
    /// What the mock AI model answers, and how many times it was asked.
    pub ai_reply: Mutex<String>,
    /// Answers taken one a call, oldest first, before `ai_reply`.
    pub ai_queue: Mutex<std::collections::VecDeque<String>>,
    pub ai_calls: AtomicUsize,
    /// Set by a test that needs to answer the item while the model writes: a model call then
    /// waits for `ai_release` after telling the test it started.
    pub ai_hold: AtomicBool,
    pub ai_started: tokio::sync::Notify,
    pub ai_release: tokio::sync::Notify,
    /// (path, body) of every model call, oldest first.
    pub ai_asked: Mutex<Vec<(String, String)>>,
}

impl Mock {
    pub fn sent(&self) -> usize {
        self.posts.lock().unwrap().len()
    }
    /// The POSTs to `/{id}/messages` (private replies and DMs) and `/{id}/comments`.
    pub fn to(&self, tail: &str) -> Vec<String> {
        let posts = self.posts.lock().unwrap();
        let hit = posts.iter().filter(|p| p.0.ends_with(tail));
        hit.map(|p| p.1.clone()).collect()
    }
}

async fn handler(State(m): State<Arc<Mock>>, method: Method, uri: Uri, body: Bytes) -> Response {
    let asked = format!("{} {}", uri.path(), String::from_utf8_lossy(&body));
    let hangs = || m.hang.lock().unwrap().iter().any(|h| asked.contains(h));
    if method == Method::POST && hangs() {
        m.hung.fetch_add(1, Ordering::SeqCst);
    }
    while hangs() {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    if method != Method::POST {
        m.gets.lock().unwrap().push(uri.path().to_owned());
        if let Some(answer) = m.graph.lock().unwrap().get(uri.path()) {
            return Json(answer.clone()).into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    }
    // Anthropic's API, and an OpenAI-compatible one under any base path.
    let openai = uri.path().ends_with("/chat/completions");
    if uri.path() == "/v1/messages" || openai {
        m.ai_calls.fetch_add(1, Ordering::SeqCst);
        let asked = (
            uri.path().to_owned(),
            String::from_utf8_lossy(&body).into_owned(),
        );
        m.ai_asked.lock().unwrap().push(asked);
        if m.ai_hold.load(Ordering::SeqCst) {
            m.ai_started.notify_one();
            m.ai_release.notified().await;
        }
        let queued = m.ai_queue.lock().unwrap().pop_front();
        let text = queued.unwrap_or_else(|| m.ai_reply.lock().unwrap().clone());
        if openai {
            return Json(json!({"choices": [{"message": {"content": text}}]})).into_response();
        }
        let usage = json!({"input_tokens": 1200, "output_tokens": 80});
        return Json(json!({"content": [{"type": "text", "text": text}], "usage": usage}))
            .into_response();
    }
    let form = String::from_utf8_lossy(&body).into_owned();
    m.posts.lock().unwrap().push((uri.path().to_owned(), form));
    let refused = |code: i64| {
        let body = json!({"error": {"message": "mock refusal", "code": code}});
        (StatusCode::BAD_REQUEST, Json(body)).into_response()
    };
    if m.refuse.lock().unwrap().iter().any(|r| asked.contains(r)) {
        return refused(200);
    }
    match m.mode.load(Ordering::SeqCst) {
        1 => refused(613),
        2 => refused(200),
        3 => refused(551),
        4 => StatusCode::BAD_GATEWAY.into_response(),
        _ => {
            Json(json!({"id": "9_9", "message_id": "mid.1", "recipient_id": "777"})).into_response()
        }
    }
}

/// What the network sent, as a test asks for it.
struct Sent<'a> {
    kind: &'static str,
    author: &'a str,
    text: &'a str,
    age_minutes: i64,
    post: &'a str,
    attachments: Vec<app::services::inbox::Attachment>,
}

impl<'a> Sent<'a> {
    /// A comment on the Page's post, from now.
    fn comment(author: &'a str, text: &'a str) -> Self {
        Self {
            kind: "comment",
            author,
            text,
            age_minutes: 0,
            post: "101_post",
            attachments: Vec::new(),
        }
    }
}

pub struct Env {
    /// The mock's address, for a team's own base URL.
    pub base: String,
    pub s: TestServer,
    pub db: DatabaseConnection,
    pub state: AppState,
    pub cookie: String,
    pub mock: Arc<Mock>,
    pub account: app::models::SocialAccount,
    pub team: Uuid,
}

pub async fn env() -> Env {
    env_with(Opts::default()).await
}

#[derive(Default, Clone, Copy)]
pub struct Opts {
    /// `META_HUMAN_AGENT`.
    pub human_agent: bool,
    /// Our own AI key is set (the mock model answers with `Mock::ai_reply`).
    pub ai_key: bool,
    /// `AI_DAILY_CAP` when set: our key's calls a team a day with billing off.
    pub ai_cap: Option<i64>,
    /// `BILLING_ENABLED`: plans cap what a team may use, and our key is paid from the plan's
    /// allowance, then credits.
    pub billing: bool,
}

pub async fn env_with(opts: Opts) -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    let mut meta = Meta::new(Some(("mapp".into(), "msecret".into())), "v26.0").unwrap();
    meta.graph_url = base.clone();
    meta.human_agent = opts.human_agent;
    config.meta = meta;
    config.ai.own_key = opts
        .ai_key
        .then(|| "sk-ant-api03-oursoursoursoursoursours".into());
    config.ai.anthropic_url = base.clone();
    // A team's own base URL may point at the mock on 127.0.0.1.
    config.ai.allow_private = true;
    if let Some(cap) = opts.ai_cap {
        config.ai.daily_cap = cap;
    }
    config.billing_enabled = opts.billing;
    let db = connect(&config).await.expect("database reachable");
    let state = AppState::new(db.clone(), &config);
    let s = TestServer::new(app::bootstrap::front_blocking(state.clone(), &config));
    let email = format!("{}@example.com", Uuid::now_v7());
    let secret = token::new();
    let b = token::new().into_bytes();
    crate::sql::magic_link(&db, &secret, &email, None, 15 * 60).await;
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
    let account = new_account(&state, &db, team, "facebook", &digits()).await;
    // AI is off until a team turns it on; these teams use ours. They count as set up for AI
    // replies, like a team that used suggestions before setup existed (`reply_setup.rs` has
    // the team that turns them on from now).
    db.execute_unprepared(&format!(
        "INSERT INTO team_ai (team_id, source) VALUES ('{team}', 'ours'); \
         INSERT INTO ai_reply_layers (id, team_id, setup_at) \
         VALUES (gen_random_uuid(), '{team}', now())"
    ))
    .await
    .unwrap();
    Env {
        base,
        s,
        db,
        state,
        cookie,
        mock,
        account,
        team,
    }
}

/// A connected account made an hour ago, so items from now count (`item.received_at` must not
/// be before it).
pub async fn new_account(
    state: &AppState,
    db: &DatabaseConnection,
    team: Uuid,
    provider: &str,
    external: &str,
) -> app::models::SocialAccount {
    let id = Uuid::now_v7();
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, access_token, \
         token_expires_at, meta, created_at) VALUES ($1, $2, $3, $4, 'page', $5, \
         now() + interval '30 days', $6, now() - interval '1 hour')",
        vec![
            id.into(),
            team.into(),
            provider.to_owned().into(),
            external.to_owned().into(),
            state.cipher.encrypt(b"pt").into(),
            json!({"page_id": external}).into(),
        ],
    ))
    .await
    .unwrap();
    crate::entities::account(db, id).await
}

impl Env {
    pub async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }

    pub async fn post(&self, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .post(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }

    pub async fn put(&self, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .put(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }

    pub async fn get(&self, path: &str) -> axum_test::TestResponse {
        self.s
            .get(path)
            .add_header("cookie", self.cookie.clone())
            .await
    }

    pub async fn delete(&self, path: &str) -> axum_test::TestResponse {
        self.s
            .delete(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .await
    }

    pub async fn patch(&self, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .patch(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }

    /// A delivery as Meta signs it with the app secret (`Meta::new`'s `msecret`).
    pub async fn deliver(&self, payload: &Value) -> axum_test::TestResponse {
        let body = serde_json::to_vec(payload).unwrap();
        let sig = socialreins_core::webhook::sign_sha256("msecret", &body);
        self.s
            .post("/webhooks/meta")
            .add_header("x-hub-signature-256", sig)
            .content_type("application/json")
            .bytes(body.into())
            .await
    }

    /// One number from SQL, aliased `n`; 0 when the query finds nothing.
    pub async fn count(&self, sql: &str) -> i64 {
        self.db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql.to_owned()))
            .await
            .unwrap()
            .map(|r| r.try_get("", "n").unwrap())
            .unwrap_or(0)
    }

    /// Creates an automation limited to the Page, unless the body names its own accounts; its id.
    pub async fn automation(&self, mut body: Value) -> String {
        if body["conditions"]["account_ids"].is_null() {
            body["conditions"]["account_ids"] = json!([self.account.id]);
        }
        let res = self.post("/v1/automations", body).await;
        assert_eq!(res.status_code(), 201, "{}", res.text());
        res.json::<Value>()["id"].as_str().unwrap().to_owned()
    }

    /// The team's account is an Instagram one from now on.
    pub async fn instagram(&mut self) {
        let id = digits();
        self.account = new_account(&self.state, &self.db, self.team, "instagram", &id).await;
    }

    /// Stores an item `age_minutes` old and runs the automations over it, as a webhook does.
    pub async fn item(
        &self,
        kind: &'static str,
        author: &str,
        text: &str,
        age_minutes: i64,
    ) -> app::models::InboxItem {
        self.item_with(kind, author, text, age_minutes, Vec::new())
            .await
    }

    pub async fn item_with(
        &self,
        kind: &'static str,
        author: &str,
        text: &str,
        age_minutes: i64,
        attachments: Vec<app::services::inbox::Attachment>,
    ) -> app::models::InboxItem {
        let item = self
            .stored(
                &self.account,
                Sent {
                    kind,
                    author,
                    text,
                    age_minutes,
                    post: "101_post",
                    attachments,
                },
            )
            .await;
        app::services::automations::run(&self.state, &self.account, &item)
            .await
            .unwrap();
        item
    }

    /// Stores a comment on `post` for one of the team's accounts and runs the automations over
    /// it, as a webhook does.
    pub async fn item_on(
        &self,
        account: &app::models::SocialAccount,
        author: &str,
        text: &str,
        post: &str,
    ) -> app::models::InboxItem {
        let item = self
            .stored(
                account,
                Sent {
                    post,
                    ..Sent::comment(author, text)
                },
            )
            .await;
        app::services::automations::run(&self.state, account, &item)
            .await
            .unwrap();
        item
    }

    /// Stores a comment and leaves the automations to the caller (to answer it first, say).
    pub async fn store_item(&self, author: &str, text: &str) -> app::models::InboxItem {
        self.stored(&self.account, Sent::comment(author, text))
            .await
    }

    /// Stores a DM for `account` on `age_minutes` and runs no automation.
    pub async fn store_dm(
        &self,
        account: &app::models::SocialAccount,
        author: &str,
        text: &str,
        age_minutes: i64,
    ) -> app::models::InboxItem {
        self.stored(
            account,
            Sent {
                kind: "dm",
                author,
                text,
                age_minutes,
                post: "101_post",
                attachments: Vec::new(),
            },
        )
        .await
    }

    async fn stored(
        &self,
        account: &app::models::SocialAccount,
        sent: Sent<'_>,
    ) -> app::models::InboxItem {
        // Graph ids are digits and underscores.
        let remote = format!("101_{}", Uuid::now_v7().as_u128() % 1_000_000_000_000);
        let fresh = Fresh {
            kind: sent.kind,
            remote_id: remote,
            remote_cid: None,
            parent: (sent.kind == "comment").then(|| sent.post.to_owned()),
            root: ((sent.kind == "comment").then(|| sent.post.to_owned()), None),
            convo_id: (sent.kind == "dm").then(|| sent.author.to_owned()),
            author: Author {
                did: sent.author.to_owned(),
                handle: None,
                display_name: Some("Ada".into()),
                avatar: None,
            },
            text: sent.text.to_owned(),
            at: (Utc::now() - Duration::minutes(sent.age_minutes)).fixed_offset(),
            permalink: None,
            story: None,
            button_payload: None,
            attachments: sent.attachments,
        };
        inbox::store(&self.db, account, fresh, self.state.billing.on())
            .await
            .unwrap()
            .expect("a new item")
    }

    /// Waits until no flow of the team has an answer it did not go on from yet.
    pub async fn answers_done(&self) {
        let sql = format!(
            "SELECT count(*) AS n FROM automation_runs WHERE team_id = '{}' AND \
             reply_item_id IS NOT NULL AND (status = 'running' OR \
             (status = 'waiting' AND awaiting_reply))",
            self.team
        );
        for _ in 0..500 {
            if self.count(&sql).await == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("a flow did not go on from its answer");
    }

    /// Waits until `n` POSTs have come that hang.
    pub async fn hanging(&self, n: usize) {
        for _ in 0..500 {
            if self.mock.hung.load(Ordering::SeqCst) >= n {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("nothing hangs");
    }

    /// Waits until the mock took `n` messages, and gives them.
    pub async fn messages(&self, n: usize) -> Vec<String> {
        for _ in 0..500 {
            let sent = self.mock.to("/messages");
            if sent.len() >= n {
                return sent;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("not {n} messages: {:?}", self.mock.to("/messages"));
    }

    /// Hits in the last day of a rate limit bucket.
    pub async fn count_hits(&self, bucket: &str) -> i64 {
        let sql = format!(
            "SELECT count(*) AS n FROM rate_limit_hits WHERE bucket = '{bucket}' \
             AND created_at > now() - interval '1 day'"
        );
        let r = self
            .db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()
            .unwrap();
        r.try_get("", "n").unwrap()
    }

    /// (status, reason) of the item's runs of the automation.
    pub async fn run(&self, automation: &str, item: Uuid) -> Option<(String, Option<String>)> {
        let sql = format!(
            "SELECT status, reason FROM automation_runs WHERE automation_id = '{automation}' \
             AND inbox_item_id = '{item}'"
        );
        let r = self
            .db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()?;
        Some((
            r.try_get("", "status").unwrap(),
            r.try_get("", "reason").unwrap(),
        ))
    }

    /// The action results the run stored, in order.
    pub async fn results(&self, automation: &str, item: Uuid) -> Value {
        let sql = format!(
            "SELECT results FROM automation_runs WHERE automation_id = '{automation}' \
             AND inbox_item_id = '{item}'"
        );
        let r = self
            .db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap();
        r.map_or(Value::Array(Vec::new()), |r| {
            r.try_get("", "results").unwrap()
        })
    }

    /// The reasons the why-not log (`automation_misses`) stores for the automation and item,
    /// sorted; empty when it reached the item and ran.
    pub async fn misses(&self, automation: &str, item: Uuid) -> Vec<String> {
        let sql = format!(
            "SELECT to_jsonb(reasons) AS reasons FROM automation_misses WHERE automation_id = '{automation}' \
             AND inbox_item_id = '{item}'"
        );
        let r = self
            .db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap();
        let Some(r) = r else {
            return Vec::new();
        };
        let mut reasons: Vec<String> = r.try_get("", "reasons").unwrap();
        reasons.sort();
        reasons
    }

    /// The reply an automation wrote and held on the item, if any.
    pub async fn draft(&self, item: Uuid) -> Option<String> {
        let sql = format!("SELECT ai_draft FROM inbox_items WHERE id = '{item}'");
        let r = self
            .db
            .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap()?;
        r.try_get::<Option<String>>("", "ai_draft").unwrap()
    }

    /// What the Comments reader lists on the "All" inbox: comments and mentions, newest first.
    pub async fn comments(&self) -> Vec<Value> {
        let res = self
            .s
            .get("/v1/inboxes")
            .add_header("cookie", self.cookie.clone())
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let inbox = res.json::<Value>()[0]["id"].as_str().unwrap().to_owned();
        let res = self
            .s
            .get(&format!("/v1/inboxes/{inbox}/items?kind=comments"))
            .add_header("cookie", self.cookie.clone())
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        res.json::<Value>()["items"].as_array().unwrap().clone()
    }
}

/// A comment automation that replies publicly, `extra` merged into its body.
pub fn reply_all(extra: Value) -> Value {
    let mut body = json!({"name": "Thanks", "trigger": "comment_received",
        "actions": [{"type": "reply_publicly", "text": "Thanks {name}!"}]});
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    body
}

/// A fresh Graph-style id: accounts and people outlive a test in the shared database.
pub fn digits() -> String {
    (Uuid::now_v7().as_u128() % 1_000_000_000_000_000).to_string()
}
