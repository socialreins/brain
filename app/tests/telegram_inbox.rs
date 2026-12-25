//! The Telegram inbox against a mock Bot API (no real call): switching it on and off, the webhook
//! (its secret, a duplicate delivery, routing to the right chat), a reply and a reaction. Needs
//! `DATABASE_URL` like the request tests.
#[path = "support/entities.rs"]
mod entities;
#[path = "support/sql.rs"]
mod sql;
use std::sync::{Arc, Mutex};

use app::{config::Config, connect, state::AppState};
use entities::inbox_items;

use app::database::{ConnectionTrait, DbBackend, Statement};
use app::services::connectors::telegram::Telegram;
use axum::{
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use axum_test::TestServer;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:3000";
const TOKEN: &str = "123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11";
const BOT: i64 = 777;
const CHANNEL: i64 = -1002;
const TALK: i64 = -1001;

#[derive(Default)]
struct Mock {
    /// (method, body)
    calls: Mutex<Vec<(String, Value)>>,
}

impl Mock {
    fn seen(&self, method: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        let hit = calls.iter().filter(|c| c.0 == method);
        hit.map(|c| c.1.clone()).collect()
    }
}

async fn handler(State(m): State<Arc<Mock>>, _: Method, uri: Uri, body: Bytes) -> Response {
    let method = uri.path().rsplit('/').next().unwrap_or_default().to_owned();
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    m.calls
        .lock()
        .unwrap()
        .push((method.clone(), parsed.clone()));
    let result = match method.as_str() {
        "getMe" => json!({"id": BOT, "is_bot": true, "username": "acme_bot"}),
        "getChat" if parsed["chat_id"] == CHANNEL => {
            json!({"id": CHANNEL, "type": "channel", "title": "Acme", "linked_chat_id": TALK})
        }
        "getChat" => json!({"id": parsed["chat_id"], "type": "group", "title": "Group"}),
        "sendMessage" => json!({"message_id": 500}),
        "setWebhook" | "deleteWebhook" | "setMessageReaction" => json!(true),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(json!({"ok": true, "result": result})).into_response()
}

struct Env {
    s: TestServer,
    db: app::database::DatabaseConnection,
    team: Uuid,
    cookie: String,
    mock: Arc<Mock>,
    /// A private chat's owner, a channel and a group of the same bot.
    owner: Uuid,
    channel: Uuid,
}

async fn env(brain_url: &str) -> Env {
    let mock = Arc::new(Mock::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    config.brain_url = brain_url.to_owned();
    config.telegram = Telegram::new(&base).unwrap();
    let db = connect(&config).await.expect("database reachable");
    let state = AppState::new(db.clone(), &config);
    let s = TestServer::new(app::bootstrap::front_blocking(state.clone(), &config));
    let kept = db.clone();
    let email = format!("{}@example.com", Uuid::now_v7());
    let secret = token::new();
    let b = token::new().into_bytes();
    sql::magic_link(&db, &secret, &email, None, 15 * 60).await;
    let res = s
        .post("/auth/magic")
        .add_header("origin", brain_url)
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
    let (owner, channel) = (Uuid::now_v7(), Uuid::now_v7());
    for (id, chat, kind) in [(owner, "-1003", "group"), (channel, "-1002", "channel")] {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO social_accounts (id, team_id, provider, external_id, access_token, meta) \
             VALUES ($1, $2, 'telegram', $3, $4, $5)",
            vec![
                id.into(),
                team.into(),
                chat.into(),
                state.cipher.encrypt(TOKEN.as_bytes()).into(),
                json!({"chat_type": kind, "bot_id": BOT, "bot_username": "acme_bot"}).into(),
            ],
        ))
        .await
        .unwrap();
    }
    Env {
        s,
        db: kept,
        team,
        cookie,
        mock,
        owner,
        channel,
    }
}

fn person() -> Value {
    json!({"id": 42, "is_bot": false, "first_name": "Ada", "username": "ada"})
}

fn dm(n: i64, text: &str) -> Value {
    json!({"update_id": n, "message": {"message_id": n, "date": 1_765_000_000,
        "chat": {"id": 42, "type": "private"}, "from": person(), "text": text}})
}

fn comment(n: i64, text: &str) -> Value {
    json!({"update_id": n, "message": {"message_id": n, "date": 1_765_000_000,
        "chat": {"id": TALK, "type": "supergroup", "title": "Talk"}, "from": person(),
        "text": text, "reply_to_message": {"message_id": 5, "is_automatic_forward": true,
            "forward_origin": {"type": "channel", "message_id": 31,
                "chat": {"id": CHANNEL, "type": "channel"}}}}})
}

impl Env {
    async fn switch(&self, account: Uuid, enabled: bool) -> axum_test::TestResponse {
        self.s
            .put(&format!("/v1/connections/{account}/telegram-inbox"))
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&json!({"enabled": enabled}))
            .await
    }
    async fn post(&self, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .post(path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    async fn hook(&self, account: Uuid, secret: &str, update: &Value) -> axum_test::TestResponse {
        self.s
            .post(&format!("/webhooks/telegram/{account}"))
            .add_header("x-telegram-bot-api-secret-token", secret)
            .json(update)
            .await
    }
    async fn items(&self, account: Uuid) -> Vec<inbox_items::Model> {
        inbox_items::Entity::find()
            .filter(inbox_items::Column::SocialAccountId.eq(account))
            .all(&crate::entities::fx().await)
            .await
            .unwrap()
    }
    /// The secret Telegram was last given.
    fn secret(&self) -> String {
        let hooks = self.mock.seen("setWebhook");
        hooks.last().unwrap()["secret_token"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

#[tokio::test]
#[serial]
async fn the_inbox_needs_a_public_address_and_leaves_telegram_alone_without_one() {
    let e = env("http://localhost:8080").await;
    let res = e.switch(e.owner, true).await;
    assert_eq!(res.status_code(), 422, "{}", res.text());
    assert_eq!(res.json::<Value>()["error"], "inbox_needs_public_address");
    assert!(e.mock.seen("setWebhook").is_empty());
    let list =
        e.s.get("/v1/connections")
            .add_header("cookie", e.cookie.clone())
            .await
            .json::<Value>();
    let mine = list
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == e.owner.to_string())
        .unwrap();
    assert_eq!(mine["telegram_inbox"], false);
}

#[tokio::test]
#[serial]
async fn the_webhook_checks_its_secret_and_stores_a_delivery_once() {
    let e = env("https://brain.example.com").await;
    // Off by default: nothing is there to call.
    let res = e.hook(e.owner, "x", &dm(1, "hi")).await;
    assert_eq!(res.status_code(), 404);
    let res = e.switch(e.owner, true).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let hooks = e.mock.seen("setWebhook");
    assert_eq!(
        hooks[0]["url"],
        format!("https://brain.example.com/webhooks/telegram/{}", e.owner)
    );
    assert_eq!(
        hooks[0]["allowed_updates"],
        json!(["message", "message_reaction"])
    );
    let secret = e.secret();
    // No secret, and a wrong one, store nothing.
    for bad in ["", "wrong"] {
        let res = e.hook(e.owner, bad, &dm(1, "hi")).await;
        assert_eq!(res.status_code(), 401, "{bad}");
    }
    assert!(e.items(e.owner).await.is_empty());
    // The same update twice is one item; Telegram retries what it was not told it was taken.
    for _ in 0..2 {
        let res = e.hook(e.owner, &secret, &dm(1, "hello bot")).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
    }
    let items = e.items(e.owner).await;
    assert_eq!(items.len(), 1);
    assert_eq!(
        (items[0].kind.as_str(), items[0].remote_id.as_str()),
        ("dm", "42:1")
    );
    assert_eq!(items[0].convo_id.as_deref(), Some("42"));
    assert_eq!(items[0].author_handle.as_deref(), Some("ada"));
    // Chatter in a group the bot is not addressed in, and a bot's message, are answered and
    // dropped.
    let chatter = json!({"update_id": 2, "message": {"message_id": 2, "date": 1_765_000_000,
        "chat": {"id": -1003, "type": "group"}, "from": person(), "text": "lunch?"}});
    assert_eq!(e.hook(e.owner, &secret, &chatter).await.status_code(), 200);
    assert_eq!(e.items(e.owner).await.len(), 1);
    // Off again: the webhook is taken away and the address stops answering.
    let res = e.switch(e.owner, false).await;
    assert_eq!(res.status_code(), 200);
    assert_eq!(e.mock.seen("deleteWebhook").len(), 1);
    assert_eq!(
        e.hook(e.owner, &secret, &dm(3, "hi")).await.status_code(),
        404
    );
}

#[tokio::test]
#[serial]
async fn a_comment_in_the_discussion_group_belongs_to_the_channel_and_is_answered_there() {
    let e = env("https://brain.example.com").await;
    // The group of the bot owns the webhook; the channel is switched on after it.
    assert_eq!(e.switch(e.owner, true).await.status_code(), 200);
    assert_eq!(e.switch(e.channel, true).await.status_code(), 200);
    // Both asked Telegram, the last call names the channel's address, and its linked group was read.
    let hooks = e.mock.seen("setWebhook");
    assert!(hooks[1]["url"]
        .as_str()
        .unwrap()
        .ends_with(&e.channel.to_string()));
    let secret = e.secret();
    // The first account still answers under the new secret, so either address may be called.
    let res = e.hook(e.channel, &secret, &comment(9, "great post")).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let items = e.items(e.channel).await;
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.kind, "comment");
    assert_eq!(item.remote_id, "-1001:9");
    assert_eq!(item.root_remote_id.as_deref(), Some("31"));
    assert_eq!(item.parent_remote_id.as_deref(), Some("-1001:5"));
    assert!(e.items(e.owner).await.is_empty());
    // A comment delivered at the other account's address finds the same account.
    let res = e.hook(e.owner, &secret, &comment(10, "second")).await;
    assert_eq!(res.status_code(), 200);
    assert_eq!(e.items(e.channel).await.len(), 2);
    // The reply goes to the group, under the comment.
    let res = e
        .post(
            &format!("/v1/inbox-items/{}/reply", item.id),
            json!({"text": "Thanks!"}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let sent = e.mock.seen("sendMessage");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["chat_id"], TALK);
    assert_eq!(sent[0]["text"], "Thanks!");
    assert_eq!(sent[0]["reply_parameters"]["message_id"], 9);
    assert!(sent[0].get("parse_mode").is_none());
    assert_eq!(res.json::<Value>()["replies"][0]["remote_id"], "-1001:500");
    // A reaction is set as the bot and kept on the item.
    let res = e
        .post(
            &format!("/v1/inbox-items/{}/reaction", item.id),
            json!({"emoji": "👍"}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let reacted = e.mock.seen("setMessageReaction");
    assert_eq!(reacted[0]["chat_id"], TALK);
    assert_eq!(reacted[0]["message_id"], 9);
    assert_eq!(
        reacted[0]["reaction"],
        json!([{"type": "emoji", "emoji": "👍"}])
    );
    assert_eq!(res.json::<Value>()["my_reaction"], "👍");
    // Switching the group off hands the webhook to the channel; switching that off removes it.
    assert_eq!(e.switch(e.channel, false).await.status_code(), 200);
    assert_eq!(
        e.mock.seen("setWebhook").len(),
        3,
        "re-pointed at the group"
    );
    assert!(e.mock.seen("deleteWebhook").is_empty());
    assert_eq!(e.switch(e.owner, false).await.status_code(), 200);
    assert_eq!(e.mock.seen("deleteWebhook").len(), 1);
}

/// A visitor may comment as their own channel; the connected channel doing so is the team.
#[tokio::test]
#[serial]
async fn a_comment_as_a_channel_is_kept_unless_it_is_the_connected_one() {
    let e = env("https://brain.example.com").await;
    assert_eq!(e.switch(e.channel, true).await.status_code(), 200);
    let secret = e.secret();
    let from = |n: i64, channel: i64| {
        let mut u = comment(n, "as a channel");
        u["message"]["from"] = json!({"id": 136_817_688, "is_bot": true, "first_name": "Channel"});
        u["message"]["sender_chat"] =
            json!({"id": channel, "type": "channel", "title": "Ada Writes"});
        u
    };
    for update in [from(20, CHANNEL), from(21, -1009)] {
        let res = e.hook(e.channel, &secret, &update).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
    }
    let items = e.items(e.channel).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].author_id, "-1009");
    assert_eq!(items[0].author_name.as_deref(), Some("Ada Writes"));
}

/// The channel's group was made after its inbox was switched on, so switching on found none.
#[tokio::test]
#[serial]
async fn a_discussion_group_added_later_is_found_by_its_first_message() {
    let e = env("https://brain.example.com").await;
    assert_eq!(e.switch(e.owner, true).await.status_code(), 200);
    assert_eq!(e.switch(e.channel, true).await.status_code(), 200);
    let secret = e.secret();
    let forget = || async {
        e.db.execute_unprepared(&format!(
            "UPDATE social_accounts SET meta = jsonb_set(meta, '{{inbox,linked_chat}}', 'null') \
             WHERE id = '{}'",
            e.channel
        ))
        .await
        .unwrap();
    };
    // A comment says whose post it answers.
    forget().await;
    let res = e.hook(e.channel, &secret, &comment(9, "first")).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(e.items(e.channel).await.len(), 1);
    // So does the copy of a post: it is no item itself, and a mention after it is found.
    forget().await;
    let copy = json!({"update_id": 10, "message": {"message_id": 10, "date": 1_765_000_000,
        "chat": {"id": TALK, "type": "supergroup"}, "text": "news", "is_automatic_forward": true,
        "from": {"id": 777_000, "is_bot": false, "first_name": "Telegram"},
        "forward_origin": {"type": "channel", "message_id": 32,
            "chat": {"id": CHANNEL, "type": "channel"}}}});
    assert_eq!(e.hook(e.channel, &secret, &copy).await.status_code(), 200);
    assert_eq!(e.items(e.channel).await.len(), 1);
    let mention = json!({"update_id": 11, "message": {"message_id": 11, "date": 1_765_000_000,
        "chat": {"id": TALK, "type": "supergroup"}, "from": person(), "text": "@acme_bot hi"}});
    assert_eq!(
        e.hook(e.channel, &secret, &mention).await.status_code(),
        200
    );
    assert_eq!(e.items(e.channel).await.len(), 2);
    // A channel whose inbox is off learns nothing and takes nothing.
    assert_eq!(e.switch(e.channel, false).await.status_code(), 200);
    let secret = e.secret();
    let res = e.hook(e.owner, &secret, &comment(12, "late")).await;
    assert_eq!(res.status_code(), 200);
    assert_eq!(e.items(e.channel).await.len(), 2);
    assert!(e.items(e.owner).await.is_empty());
}

#[tokio::test]
#[serial]
async fn a_dm_is_answered_in_the_private_chat_and_a_refusal_says_why() {
    let e = env("https://brain.example.com").await;
    assert_eq!(e.switch(e.owner, true).await.status_code(), 200);
    let secret = e.secret();
    assert_eq!(
        e.hook(e.owner, &secret, &dm(7, "help")).await.status_code(),
        200
    );
    let item = e.items(e.owner).await[0].id;
    let path = format!("/v1/inbox-items/{item}/reply");
    let res = e.post(&path, json!({"text": "x".repeat(4097)})).await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "invalid_text");
    assert!(e.mock.seen("sendMessage").is_empty());
    let res = e.post(&path, json!({"text": "On it."})).await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let sent = e.mock.seen("sendMessage");
    assert_eq!(sent[0]["chat_id"], 42);
    assert!(
        sent[0].get("reply_parameters").is_none(),
        "a DM is not quoted"
    );
}

/// A post keeps every message it made (an album is one per photo), and one in a group is answered
/// by the chat's own message id: the comment belongs to the post either way.
#[tokio::test]
#[serial]
async fn a_comment_finds_its_post_in_an_album_and_in_a_group() {
    let e = env("https://brain.example.com").await;
    assert_eq!(e.switch(e.owner, true).await.status_code(), 200);
    assert_eq!(e.switch(e.channel, true).await.status_code(), 200);
    let secret = e.secret();
    let post = |remote: &'static str, account: Uuid| {
        let (db, team, id) = (e.db.clone(), e.team, Uuid::now_v7());
        async move {
            db.execute_unprepared(&format!(
                "INSERT INTO social_sets (id, team_id, name) VALUES ('{id}', '{team}', 'set {remote}'); \
                 INSERT INTO posts (id, team_id, social_set_id, platform, status) \
                 VALUES ('{id}', '{team}', '{id}', 'telegram', 'published'); \
                 INSERT INTO post_targets (id, post_id, social_account_id, status, remote_id) \
                 VALUES ('{}', '{id}', '{account}', 'published', '{remote}')",
                Uuid::now_v7()
            ))
            .await
            .unwrap();
            id
        }
    };
    let album = post("30,31,32", e.channel).await;
    let said = post("7", e.owner).await;
    // Under the channel's album: its second message is what the group's copy was made from.
    e.hook(e.channel, &secret, &comment(9, "great post")).await;
    assert_eq!(e.items(e.channel).await[0].post_id, Some(album));
    // In the group the bot posts to: an answer to its message 7, and one to a message no post made.
    let answer = |n: i64, to: i64| {
        json!({"update_id": n, "message": {"message_id": n, "date": 1_765_000_000,
            "chat": {"id": -1003, "type": "group"}, "from": person(), "text": "nice",
            "reply_to_message": {"message_id": to, "from": {"id": BOT, "is_bot": true}}}})
    };
    e.hook(e.owner, &secret, &answer(20, 7)).await;
    e.hook(e.owner, &secret, &answer(21, 8)).await;
    let mut items = e.items(e.owner).await;
    items.sort_by(|a, b| a.remote_id.cmp(&b.remote_id));
    let posts: Vec<_> = items.iter().map(|i| i.post_id).collect();
    assert_eq!(posts, [Some(said), None]);
}
