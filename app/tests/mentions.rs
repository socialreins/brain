//! "Mention one of your own posts" (`{{post:<number>}}`) against mock Bluesky, Mastodon, Threads
//! and X (no real network): the token is removed at publish, the picked post is quoted or
//! reposted where the network can, take down undoes a repost, and a post that cannot be picked is
//! refused when saved. Needs `DATABASE_URL` like the request tests.
#[path = "support/sql.rs"]
mod sql;
use std::{
    sync::{Arc, Mutex},
    time::Duration as Wait,
};

use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};
use app::services::connectors::{telegram::Telegram, threads::Threads, x::X};
use app::services::media::Media;
use app::services::{metrics, publish};
use app::{config::Config, connect, state::AppState};
use axum::{
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use axum_test::TestServer;
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:3000";
const BRAIN: &str = "https://brain.test";

fn media_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("brain-mentions-test-media");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Default)]
struct Mock {
    /// (method, path, body) of every call.
    calls: Mutex<Vec<(String, String, Value)>>,
    made: Mutex<u32>,
    /// The `mastodon` API version the Mastodon instance says it has.
    mastodon_api: Mutex<u64>,
    /// What posting a Mastodon status that quotes answers: 0 takes it, else this status.
    quote_status: Mutex<u16>,
    /// The Mastodon status that reads answer 404 for.
    gone: Mutex<String>,
    /// What LinkedIn answers a post that reshares: 0 takes it, else this status.
    reshare_status: Mutex<u16>,
    /// The mock's own origin, for the upload URL LinkedIn hands out.
    base: Mutex<String>,
}

impl Mock {
    fn next(&self) -> u32 {
        let mut made = self.made.lock().unwrap();
        *made += 1;
        *made
    }
    fn seen(&self, method: &str, path: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        let hit = calls.iter().filter(|c| c.0 == method && c.1 == path);
        hit.map(|c| c.2.clone()).collect()
    }
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
    fn clear(&self) {
        self.calls.lock().unwrap().clear();
    }
}

/// A JSON or a urlencoded body as JSON.
fn parsed(body: &[u8]) -> Value {
    if let Ok(v) = serde_json::from_slice(body) {
        return v;
    }
    let query = String::from_utf8_lossy(body);
    let form = reqwest::Url::parse(&format!("http://form/?{query}")).unwrap();
    Value::Object(
        form.query_pairs()
            .map(|(k, v)| (k.into_owned(), Value::String(v.into_owned())))
            .collect(),
    )
}

async fn handler(State(m): State<Arc<Mock>>, method: Method, uri: Uri, body: Bytes) -> Response {
    let path = uri.path().to_owned();
    let sent = parsed(&body);
    m.calls
        .lock()
        .unwrap()
        .push((method.to_string(), path.clone(), sent.clone()));
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method.as_str(), segments.as_slice()) {
        // Bluesky
        ("POST", ["xrpc", "com.atproto.server.createSession"]) => Json(json!({
            "did": "did:plc:us", "handle": "us.test", "accessJwt": "a.b.c", "refreshJwt": "r"
        }))
        .into_response(),
        ("POST", ["xrpc", "com.atproto.repo.createRecord"]) => {
            let collection = sent["collection"].as_str().unwrap_or_default();
            let n = m.next();
            Json(json!({"uri": format!("at://did:plc:us/{collection}/r{n}"),
                "cid": format!("cid{n}")}))
            .into_response()
        }
        ("POST", ["xrpc", "com.atproto.repo.deleteRecord"]) => Json(json!({})).into_response(),
        // Mastodon
        ("GET", ["api", "v2", "instance"]) => Json(json!({
            "domain": "m.example", "configuration": {"statuses": {}},
            "api_versions": {"mastodon": *m.mastodon_api.lock().unwrap()}
        }))
        .into_response(),
        ("POST", ["api", "v1", "statuses"]) => {
            let status = *m.quote_status.lock().unwrap();
            if status != 0 && sent["quoted_status_id"].is_string() {
                let code = StatusCode::from_u16(status).unwrap();
                return (code, Json(json!({"error": "Record not found"}))).into_response();
            }
            let n = 100 + m.next();
            Json(json!({"id": n.to_string(), "url": format!("https://m.example/@us/{n}")}))
                .into_response()
        }
        ("POST", ["api", "v1", "statuses", id, "reblog"]) => {
            // Slow enough that a second repost due in the same round runs beside this one.
            tokio::time::sleep(Wait::from_millis(300)).await;
            let n = 100 + m.next();
            Json(json!({"id": n.to_string(), "reblog": {"id": id}})).into_response()
        }
        ("POST", ["api", "v1", "statuses", id, "unreblog"]) => {
            Json(json!({"id": id, "reblogged": false})).into_response()
        }
        ("GET", ["api", "v1", "statuses", id]) => {
            if *m.gone.lock().unwrap() == *id {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": "Record not found"})),
                )
                    .into_response();
            }
            Json(json!({"id": id, "favourites_count": 1})).into_response()
        }
        ("DELETE", ["api", "v1", "statuses", id]) => Json(json!({"id": id})).into_response(),
        // Threads
        ("POST", ["v1.0", "1", "threads"]) => {
            Json(json!({"id": format!("C{}", m.next())})).into_response()
        }
        ("POST", ["v1.0", "1", "threads_publish"]) => {
            Json(json!({"id": format!("{}", 500 + m.next())})).into_response()
        }
        ("POST", ["v1.0", _, "repost"]) => {
            Json(json!({"id": format!("{}", 900 + m.next())})).into_response()
        }
        ("GET", ["v1.0", _]) if uri.query().unwrap_or_default().contains("status") => {
            Json(json!({"status": "FINISHED"})).into_response()
        }
        ("GET", ["v1.0", id]) => {
            Json(json!({"permalink": format!("https://www.threads.com/@us/post/{id}")}))
                .into_response()
        }
        ("DELETE", ["v1.0", id]) if !id.starts_with("111_") => {
            Json(json!({"success": true, "deleted_id": id})).into_response()
        }
        // X
        ("POST", ["2", "tweets"]) => (
            StatusCode::CREATED,
            Json(json!({"data": {"id": format!("{}", 700 + m.next()), "text": "x"}})),
        )
            .into_response(),
        ("POST", ["2", "users", "1", "retweets"]) => {
            Json(json!({"data": {"retweeted": true}})).into_response()
        }
        ("DELETE", ["2", "users", "1", "retweets", _]) => {
            Json(json!({"data": {"retweeted": false}})).into_response()
        }
        ("DELETE", ["2", "tweets", _]) => Json(json!({"data": {"deleted": true}})).into_response(),
        // LinkedIn
        ("POST", ["rest", "posts"]) => {
            let status = *m.reshare_status.lock().unwrap();
            if status != 0 && sent["reshareContext"].is_object() {
                let code = StatusCode::from_u16(status).unwrap();
                return (code, Json(json!({"message": "Cannot reshare"}))).into_response();
            }
            let urn = format!("urn:li:share:{}", m.next());
            (StatusCode::CREATED, [("x-restli-id", urn)]).into_response()
        }
        ("DELETE", ["rest", "posts", _]) => StatusCode::NO_CONTENT.into_response(),
        ("POST", ["rest", "images"]) => {
            let url = format!("{}/up", m.base.lock().unwrap());
            Json(json!({"value": {"uploadUrl": url, "image": "urn:li:image:1"}})).into_response()
        }
        ("PUT", ["up"]) => StatusCode::CREATED.into_response(),
        // Facebook
        ("POST", [_, "111", "feed"]) => {
            Json(json!({"id": format!("111_{}", m.next())})).into_response()
        }
        ("DELETE", [_, id]) if id.starts_with("111_") => {
            Json(json!({"success": true})).into_response()
        }
        // Telegram
        ("POST", [_, "sendMessage"]) => {
            Json(json!({"ok": true, "result": {"message_id": m.next()}})).into_response()
        }
        ("POST", [_, "deleteMessage" | "deleteMessages"]) => {
            Json(json!({"ok": true, "result": true})).into_response()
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
    team: Uuid,
    set: Uuid,
}

/// A team with one account on each of Bluesky, Mastodon, Threads and X, all in its default set.
async fn env() -> Env {
    env_with(false).await
}

async fn env_with(billing: bool) -> Env {
    let mock = Arc::new(Mock::default());
    *mock.mastodon_api.lock().unwrap() = 7;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(handler).with_state(mock.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    config.billing_enabled = billing;
    config.bluesky.appview = base.clone();
    config.bluesky.plc = base.clone();
    config.bluesky.video = base.clone();
    config.bluesky.allow_insecure_pds = true;
    config.mastodon.test_origin = Some(base.clone());
    let mut threads = Threads::new(Some(("app".into(), "secret".into()))).unwrap();
    threads.graph_url = base.clone();
    threads.publish_wait = Wait::from_millis(1);
    threads.poll_every = Wait::from_millis(1);
    config.threads = threads;
    let mut x = X::new(Some(("app".into(), "secret".into()))).unwrap();
    x.api_url = base.clone();
    config.x = x;
    *mock.base.lock().unwrap() = base.clone();
    config.linkedin.api_url = base.clone();
    config.meta.graph_url = base.clone();
    config.telegram = Telegram::new(&base).unwrap();
    let disk = object_store::local::LocalFileSystem::new_with_prefix(media_dir())
        .unwrap()
        .with_automatic_cleanup(true);
    config.media = Media::new(Arc::new(disk), true);
    let db = connect(&config).await.expect("database reachable");
    let mut state = AppState::new(db.clone(), &config);
    // Upload links only: sign-in still checks the real brain URL.
    state.media = state.media.clone().linked(BRAIN, state.cipher.clone());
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
    let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let team: Uuid = s
        .get("/v1/team")
        .add_header("cookie", cookie.clone())
        .await
        .json::<Value>()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!("SELECT id FROM social_sets WHERE team_id = '{team}' AND is_default"),
        ))
        .await
        .unwrap()
        .unwrap();
    let set: Uuid = row.try_get("", "id").unwrap();
    let env = Env {
        s,
        db,
        state,
        cookie,
        mock,
        team,
        set,
    };
    env.account("bluesky", "did:plc:us", json!({ "pds": base }))
        .await;
    env.account("mastodon", "9", json!({"host": "m.example"}))
        .await;
    env.account("threads", "1", json!({})).await;
    env.account(
        "x",
        "1",
        json!({"scope": "tweet.read tweet.write users.read offline.access media"}),
    )
    .await;
    env
}

impl Env {
    async fn handle(&self, account: Uuid, handle: Option<&str>) {
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE social_accounts SET handle = $2 WHERE id = $1",
                vec![account.into(), handle.map(str::to_owned).into()],
            ))
            .await
            .unwrap();
    }

    async fn account(&self, provider: &str, external: &str, meta: Value) -> Uuid {
        let id = Uuid::now_v7();
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO social_accounts (id, team_id, provider, external_id, handle, \
                 access_token, token_expires_at, meta) VALUES ($1, $2, $3, $4, 'us', $5, \
                 now() + interval '40 days', $6)",
                vec![
                    id.into(),
                    self.team.into(),
                    provider.into(),
                    // Unique across tests: an account is one per team and external id.
                    external.into(),
                    self.state.cipher.encrypt(b"tok").into(),
                    meta.into(),
                ],
            ))
            .await
            .unwrap();
        self.sql(&format!(
            "INSERT INTO social_account_social_set (social_account_id, social_set_id) \
             VALUES ('{id}', '{}')",
            self.set
        ))
        .await;
        id
    }

    async fn sql(&self, sql: &str) {
        self.db.execute_unprepared(sql).await.unwrap();
    }

    async fn request(&self, method: Method, path: &str, body: Value) -> axum_test::TestResponse {
        self.s
            .method(method, path)
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }

    async fn save(&self, platform: &str, body: &str) -> axum_test::TestResponse {
        let input = json!({"platform": platform, "body": body, "social_set_id": self.set,
            "scheduled_at": "2020-01-01T00:00:00Z"});
        self.request(Method::POST, "/v1/posts", input).await
    }

    /// A post that is due, published by one round. The post as the API answers it.
    async fn publish(&self, platform: &str, body: &str) -> Value {
        let res = self.save(platform, body).await;
        assert_eq!(res.status_code(), 201, "{}", res.text());
        let id = res.json::<Value>()["id"].as_str().unwrap().to_owned();
        publish::tick(&self.state).await.unwrap();
        self.post(&id).await
    }

    async fn post(&self, id: &str) -> Value {
        let res = self
            .request(Method::GET, &format!("/v1/posts/{id}"), json!({}))
            .await;
        res.assert_status_ok();
        res.json()
    }

    async fn take_down(&self, post: &Value) {
        let path = format!("/v1/posts/{}", post["id"].as_str().unwrap());
        let res = self.request(Method::DELETE, &path, json!({})).await;
        assert!(res.status_code().is_success(), "{}", res.text());
    }
}

fn mention(post: &Value) -> String {
    format!("{{{{post:{}}}}}", post["number"])
}

fn published(post: &Value) -> &Value {
    assert_eq!(post["status"], "published", "{post}");
    &post["targets"][0]
}

/// The records created in `collection`.
fn records(mock: &Mock, collection: &str) -> Vec<Value> {
    mock.seen("POST", "/xrpc/com.atproto.repo.createRecord")
        .into_iter()
        .filter(|c| c["collection"] == collection)
        .map(|c| c["record"].clone())
        .collect()
}

#[tokio::test]
#[serial]
async fn bluesky_quotes_with_text_and_reposts_a_token_alone() {
    let e = env().await;
    let first = e.publish("bluesky", "the original").await;
    let original = published(&first).clone();
    e.mock.clear();

    let quote = e
        .publish("bluesky", &format!("Read this {} again", mention(&first)))
        .await;
    assert_eq!(published(&quote)["share"], "quote");
    let record = records(&e.mock, "app.bsky.feed.post").remove(0);
    assert_eq!(record["text"], "Read this again");
    assert_eq!(record["embed"]["$type"], "app.bsky.embed.record");
    assert_eq!(record["embed"]["record"]["uri"], original["remote_id"]);
    assert_eq!(record["embed"]["record"]["cid"], "cid1");
    e.mock.clear();

    let repost = e.publish("bluesky", &mention(&first)).await;
    let target = published(&repost).clone();
    assert_eq!(target["share"], "repost");
    assert_eq!(target["remote_url"], original["remote_url"]);
    assert!(records(&e.mock, "app.bsky.feed.post").is_empty());
    let record = records(&e.mock, "app.bsky.feed.repost").remove(0);
    assert_eq!(record["$type"], "app.bsky.feed.repost");
    assert_eq!(record["subject"]["uri"], original["remote_id"]);
    assert_eq!(record["subject"]["cid"], "cid1");

    // A repost of a repost reposts the original.
    e.mock.clear();
    let again = e.publish("bluesky", &mention(&repost)).await;
    assert_eq!(published(&again)["share"], "repost");
    let record = records(&e.mock, "app.bsky.feed.repost").remove(0);
    assert_eq!(record["subject"]["uri"], original["remote_id"]);

    // Taking a repost down undoes it and leaves the original up.
    e.mock.clear();
    e.take_down(&repost).await;
    let deleted = e.mock.seen("POST", "/xrpc/com.atproto.repo.deleteRecord");
    assert_eq!(deleted.len(), 1, "{deleted:?}");
    assert_eq!(deleted[0]["collection"], "app.bsky.feed.repost");
    let rkey = target["remote_id"].as_str().unwrap().rsplit('/').next();
    assert_eq!(deleted[0]["rkey"].as_str(), rkey);
    let gone = e.post(repost["id"].as_str().unwrap()).await;
    assert_eq!(gone["status"], "deleted");
    assert_eq!(
        e.post(first["id"].as_str().unwrap()).await["status"],
        "published"
    );
}

#[tokio::test]
#[serial]
async fn a_post_that_is_not_up_on_the_account_is_only_removed() {
    let e = env().await;
    let draft = e
        .request(
            Method::POST,
            "/v1/posts",
            json!({"platform": "bluesky", "body": "not yet", "social_set_id": e.set}),
        )
        .await;
    assert_eq!(draft.status_code(), 201, "{}", draft.text());
    let draft: Value = draft.json();
    let on_mastodon = e.publish("mastodon", "somewhere else").await;
    e.mock.clear();

    for other in [&draft, &on_mastodon] {
        let p = e
            .publish("bluesky", &format!("see {}", mention(other)))
            .await;
        assert_eq!(published(&p)["share"], Value::Null);
        let record = records(&e.mock, "app.bsky.feed.post").pop().unwrap();
        assert_eq!(record["text"], "see");
        assert!(record["embed"].is_null(), "{record}");
    }

    // Nothing left to post: the target says so and nothing is sent.
    e.mock.clear();
    let p = e.publish("bluesky", &mention(&draft)).await;
    assert_eq!(p["status"], "failed", "{p}");
    let why = p["targets"][0]["error"].as_str().unwrap();
    assert!(why.contains(&format!("#{}", draft["number"])), "{why}");
    assert!(why.contains("Nothing was posted"), "{why}");
    assert_eq!(e.mock.count(), 0);
}

#[tokio::test]
#[serial]
async fn a_sibling_in_the_group_stands_for_the_picked_post() {
    let e = env().await;
    let res = e
        .request(
            Method::POST,
            "/v1/post-groups",
            json!({"social_set_id": e.set, "platforms": ["bluesky", "mastodon"],
                "body": "both", "scheduled_at": "2020-01-01T00:00:00Z"}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let group: Value = res.json();
    publish::tick(&e.state).await.unwrap();
    let posts = group["posts"].as_array().unwrap();
    let of = |platform: &str| {
        posts
            .iter()
            .find(|p| p["platform"] == platform)
            .unwrap()
            .clone()
    };
    let sibling = e.post(of("mastodon")["id"].as_str().unwrap()).await;
    let id = published(&sibling)["remote_id"]
        .as_str()
        .unwrap()
        .to_owned();
    e.mock.clear();
    // The Bluesky post is picked; the Mastodon post boosts the group's Mastodon one.
    let p = e.publish("mastodon", &mention(&of("bluesky"))).await;
    assert_eq!(published(&p)["share"], "repost");
    let path = format!("/api/v1/statuses/{id}/reblog");
    assert_eq!(e.mock.seen("POST", &path).len(), 1);
}

#[tokio::test]
#[serial]
async fn mastodon_quotes_where_the_server_can_and_boosts_a_token_alone() {
    let e = env().await;
    let first = e.publish("mastodon", "the original").await;
    let id = published(&first)["remote_id"].as_str().unwrap().to_owned();
    e.mock.clear();

    let body = format!("look {}", mention(&first));
    let quote = e.publish("mastodon", &body).await;
    assert_eq!(published(&quote)["share"], "quote");
    let sent = e.mock.seen("POST", "/api/v1/statuses").remove(0);
    assert_eq!(sent["status"], "look");
    assert_eq!(sent["quoted_status_id"], id.as_str());

    // A server before 4.5 gets the text alone.
    *e.mock.mastodon_api.lock().unwrap() = 6;
    e.mock.clear();
    let plain = e.publish("mastodon", &body).await;
    assert_eq!(published(&plain)["share"], Value::Null);
    let sent = e.mock.seen("POST", "/api/v1/statuses").remove(0);
    assert!(sent.get("quoted_status_id").is_none(), "{sent}");

    let boost = e.publish("mastodon", &mention(&first)).await;
    let target = published(&boost).clone();
    assert_eq!(target["share"], "repost");
    assert_ne!(target["remote_id"], id.as_str());
    let path = format!("/api/v1/statuses/{id}/reblog");
    assert_eq!(e.mock.seen("POST", &path).len(), 1);

    // Its numbers are not read: they are the original's.
    let of = |p: &Value| p["id"].as_str().unwrap().parse::<Uuid>().unwrap();
    assert!(metrics::of_post(&e.state, of(&boost))
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        metrics::of_post(&e.state, of(&first)).await.unwrap().len(),
        1
    );

    e.mock.clear();
    e.take_down(&boost).await;
    let path = format!("/api/v1/statuses/{id}/unreblog");
    assert_eq!(e.mock.seen("POST", &path).len(), 1);
    assert!(e
        .mock
        .seen("DELETE", &format!("/api/v1/statuses/{id}"))
        .is_empty());
}

#[tokio::test]
#[serial]
async fn a_quote_is_dropped_only_after_a_clear_refusal_of_a_gone_original() {
    let e = env().await;
    let first = e.publish("mastodon", "the original").await;
    let id = published(&first)["remote_id"].as_str().unwrap().to_owned();
    let body = format!("look {}", mention(&first));

    // Refused and the original is still there: the refusal stands.
    *e.mock.quote_status.lock().unwrap() = 422;
    e.mock.clear();
    let p = e.publish("mastodon", &body).await;
    assert_eq!(p["status"], "failed", "{p}");
    assert_eq!(e.mock.seen("POST", "/api/v1/statuses").len(), 1);

    // Unclear: it may have posted, so nothing is sent again, gone original or not.
    *e.mock.gone.lock().unwrap() = id.clone();
    *e.mock.quote_status.lock().unwrap() = 500;
    e.mock.clear();
    let p = e.publish("mastodon", &body).await;
    assert_eq!(p["status"], "failed", "{p}");
    assert_eq!(e.mock.seen("POST", "/api/v1/statuses").len(), 1);

    // Refused and the original is gone: the post goes out without the quote.
    *e.mock.quote_status.lock().unwrap() = 404;
    e.mock.clear();
    let p = e.publish("mastodon", &body).await;
    assert_eq!(published(&p)["share"], Value::Null);
    let sent = e.mock.seen("POST", "/api/v1/statuses");
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].get("quoted_status_id").is_none());
}

#[tokio::test]
#[serial]
async fn threads_quotes_and_reposts() {
    let e = env().await;
    let first = e.publish("threads", "the original").await;
    let id = published(&first)["remote_id"].as_str().unwrap().to_owned();
    e.mock.clear();

    let quote = e
        .publish("threads", &format!("look {}", mention(&first)))
        .await;
    assert_eq!(published(&quote)["share"], "quote");
    let sent = e.mock.seen("POST", "/v1.0/1/threads").remove(0);
    assert_eq!(sent["text"], "look");
    assert_eq!(sent["quote_post_id"], id.as_str());
    e.mock.clear();

    let repost = e.publish("threads", &mention(&first)).await;
    let target = published(&repost).clone();
    assert_eq!(target["share"], "repost");
    assert_eq!(e.mock.seen("POST", &format!("/v1.0/{id}/repost")).len(), 1);
    assert!(e.mock.seen("POST", "/v1.0/1/threads").is_empty());

    e.mock.clear();
    e.take_down(&repost).await;
    let repost_id = target["remote_id"].as_str().unwrap();
    assert_eq!(
        e.mock.seen("DELETE", &format!("/v1.0/{repost_id}")).len(),
        1
    );
    assert!(e.mock.seen("DELETE", &format!("/v1.0/{id}")).is_empty());
}

#[tokio::test]
#[serial]
async fn x_reposts_only_and_a_repost_costs_one_credit() {
    let e = env_with(true).await;
    e.sql(&format!(
        "INSERT INTO subscriptions (team_id, plan_id, provider, status) \
         VALUES ('{}', 'scheduler', 'comp', 'active') \
         ON CONFLICT (team_id) DO UPDATE SET status = 'active', provider = 'comp'; \
         INSERT INTO credit_ledger (id, team_id, kind, amount, reason, ref) \
         VALUES (gen_random_uuid(), '{}', 'x', 5, 'test', '{}')",
        e.team,
        e.team,
        Uuid::now_v7()
    ))
    .await;
    let balance = || async {
        app::services::billing::balance(&e.db, e.team, app::services::billing::Kind::X)
            .await
            .unwrap()
    };
    let first = e.publish("x", "the original").await;
    let id = published(&first)["remote_id"].as_str().unwrap().to_owned();
    e.mock.clear();

    // No quote and no address: X charges far more for a post with a link.
    let text = e.publish("x", &format!("look {}", mention(&first))).await;
    assert_eq!(published(&text)["share"], Value::Null);
    let sent = e.mock.seen("POST", "/2/tweets").remove(0);
    assert_eq!(sent, json!({"text": "look"}));
    assert_eq!(balance().await, 3);
    e.mock.clear();

    let repost = e.publish("x", &mention(&first)).await;
    assert_eq!(published(&repost)["share"], "repost");
    let sent = e.mock.seen("POST", "/2/users/1/retweets");
    assert_eq!(sent, [json!({"tweet_id": id})]);
    assert!(e.mock.seen("POST", "/2/tweets").is_empty());
    assert_eq!(balance().await, 2);

    e.mock.clear();
    e.take_down(&repost).await;
    let path = format!("/2/users/1/retweets/{id}");
    assert_eq!(e.mock.seen("DELETE", &path).len(), 1);
    assert!(e.mock.seen("DELETE", &format!("/2/tweets/{id}")).is_empty());
}

#[tokio::test]
#[serial]
async fn an_account_reposts_a_post_once_while_that_repost_is_up() {
    let e = env_with(true).await;
    e.sql(&format!(
        "INSERT INTO subscriptions (team_id, plan_id, provider, status) \
         VALUES ('{}', 'scheduler', 'comp', 'active') \
         ON CONFLICT (team_id) DO UPDATE SET status = 'active', provider = 'comp'; \
         INSERT INTO credit_ledger (id, team_id, kind, amount, reason, ref) \
         VALUES (gen_random_uuid(), '{}', 'x', 5, 'test', '{}')",
        e.team,
        e.team,
        Uuid::now_v7()
    ))
    .await;
    let balance = || async {
        app::services::billing::balance(&e.db, e.team, app::services::billing::Kind::X)
            .await
            .unwrap()
    };
    for platform in ["x", "mastodon"] {
        let first = e.publish(platform, "the original").await;
        let repost = e.publish(platform, &mention(&first)).await;
        assert_eq!(published(&repost)["share"], "repost");
        let left = balance().await;
        e.mock.clear();

        let again = e.publish(platform, &mention(&first)).await;
        assert_eq!(again["status"], "failed", "{again}");
        let error = again["targets"][0]["error"].as_str().unwrap_or_default();
        assert!(error.contains("already reposted"), "{again}");
        assert_eq!(e.mock.count(), 0, "{platform}");
        assert_eq!(balance().await, left);

        // Taken down, it can be reposted anew.
        e.take_down(&repost).await;
        let anew = e.publish(platform, &mention(&first)).await;
        assert_eq!(published(&anew)["share"], "repost");
    }
}

#[tokio::test]
#[serial]
async fn two_reposts_due_together_repost_once_and_one_says_so() {
    let e = env().await;
    let first = e.publish("mastodon", "the original").await;
    let id = published(&first)["remote_id"].as_str().unwrap().to_owned();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let res = e.save("mastodon", &mention(&first)).await;
        assert_eq!(res.status_code(), 201, "{}", res.text());
        ids.push(res.json::<Value>()["id"].as_str().unwrap().to_owned());
    }
    e.mock.clear();
    publish::tick(&e.state).await.unwrap();

    let (a, b) = (e.post(&ids[0]).await, e.post(&ids[1]).await);
    let mut states = [a["status"].clone(), b["status"].clone()];
    states.sort_by_key(Value::to_string);
    assert_eq!(states, [json!("failed"), json!("published")], "{a} {b}");
    let path = format!("/api/v1/statuses/{id}/reblog");
    assert_eq!(e.mock.seen("POST", &path).len(), 1);
    let lost = if a["status"] == "failed" { a } else { b };
    let error = lost["targets"][0]["error"].as_str().unwrap_or_default();
    assert!(error.contains("already reposted"), "{lost}");
}

#[tokio::test]
#[serial]
async fn a_repost_with_an_unknown_outcome_is_not_matched_by_its_empty_text() {
    let e = env().await;
    let first = e.publish("bluesky", "the original").await;
    let repost = e.publish("bluesky", &mention(&first)).await;
    let id = published(&repost)["id"].as_str().unwrap().to_owned();
    let error = "Timed out; it may have posted, check the account.";
    e.sql(&format!(
        "UPDATE post_targets SET status = 'failed', error = '{error}', remote_id = NULL, \
         share = NULL, updated_at = now() - interval '1 hour' WHERE id = '{id}'"
    ))
    .await;
    e.mock.clear();
    app::jobs::unknown_outcome::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.count(), 0);
}

#[tokio::test]
#[serial]
async fn a_public_page_does_not_show_the_token() {
    let e = env().await;
    let first = e.publish("bluesky", "the original").await;
    let quote = e
        .publish("bluesky", &format!("more {}", mention(&first)))
        .await;
    let path = format!("/v1/posts/{}/page", quote["id"].as_str().unwrap());
    e.request(Method::PATCH, "/v1/team", json!({"public_pages": true}))
        .await
        .assert_status_ok();
    let res = e
        .request(Method::PUT, &path, json!({"enabled": true, "details": ""}))
        .await;
    res.assert_status_ok();
    let code = res.json::<Value>()["code"].as_str().unwrap().to_owned();
    let page = e
        .request(Method::GET, &format!("/v1/public/pages/{code}"), json!({}))
        .await;
    assert_eq!(page.json::<Value>()["body"], "more");
}

#[tokio::test]
#[serial]
async fn a_mention_that_cannot_work_is_refused_when_saved() {
    let e = env().await;
    let first = e.publish("bluesky", "the original").await;
    let m = mention(&first);
    let refused = |res: axum_test::TestResponse, code: &str| {
        assert_eq!(res.status_code(), 422, "{}", res.text());
        assert_eq!(res.json::<Value>()["error"], code, "{}", res.text());
    };
    refused(
        e.save("bluesky", "see {{post:999999999}}").await,
        "mention_unknown",
    );
    refused(
        e.save("bluesky", &format!("{m} {m}")).await,
        "mention_limit",
    );
    let base = json!({"platform": "bluesky", "social_set_id": e.set, "body": "root"});
    let mut thread = base.clone();
    thread["thread"] = json!([{"body": format!("part {m}")}]);
    refused(
        e.request(Method::POST, "/v1/posts", thread).await,
        "mention_place",
    );
    let mut comment = base.clone();
    comment["platform"] = json!("linkedin");
    comment["first_comment"] = json!(m);
    refused(
        e.request(Method::POST, "/v1/posts", comment).await,
        "mention_place",
    );
    // A thread needs its first post to say something of its own.
    let mut bare = base.clone();
    bare["body"] = json!(m);
    bare["thread"] = json!([{"body": "part"}]);
    refused(
        e.request(Method::POST, "/v1/posts", bare).await,
        "mention_thread_empty",
    );
    // Another team's post is as unknown as none.
    let other = env().await;
    refused(other.save("bluesky", &m).await, "mention_unknown");
    // Itself, or a copy of itself in its group.
    let draft = e.request(Method::POST, "/v1/posts", base.clone()).await;
    let draft: Value = draft.json();
    let mut own = base.clone();
    own["body"] = json!(format!("me {}", mention(&draft)));
    let path = format!("/v1/posts/{}", draft["id"].as_str().unwrap());
    refused(e.request(Method::PUT, &path, own).await, "mention_self");
    // The token is not counted: 300 graphemes of Bluesky text still fit beside it.
    let long = format!("{} {m}", "a".repeat(300));
    let res = e.save("bluesky", &long).await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
}

/// LinkedIn, a Facebook Page and a public Telegram channel beside the accounts of `env`.
async fn env_more() -> Env {
    let e = env().await;
    e.account("linkedin", "abc", json!({})).await;
    e.account("facebook", "111", json!({})).await;
    let chat = e.account("telegram", "-1001", json!({})).await;
    e.handle(chat, Some("@us_channel")).await;
    e
}

/// What LinkedIn was asked to post.
fn linkedin_posts(mock: &Mock) -> Vec<Value> {
    mock.seen("POST", "/rest/posts")
}

fn telegram_texts(mock: &Mock) -> Vec<String> {
    let calls = mock.calls.lock().unwrap();
    let sent = calls.iter().filter(|c| c.1.ends_with("/sendMessage"));
    sent.map(|c| c.2["text"].as_str().unwrap().to_owned())
        .collect()
}

fn facebook_messages(mock: &Mock) -> Vec<String> {
    let calls = mock.calls.lock().unwrap();
    let sent = calls.iter().filter(|c| c.1.ends_with("/111/feed"));
    sent.map(|c| c.2["message"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
#[serial]
async fn linkedin_reshares_with_text_and_with_a_token_alone() {
    let e = env_more().await;
    let first = e.publish("linkedin", "the original").await;
    let original = published(&first)["remote_id"].clone();
    e.mock.clear();

    let quote = e
        .publish("linkedin", &format!("Read this {}", mention(&first)))
        .await;
    assert_eq!(published(&quote)["share"], "quote");
    let sent = linkedin_posts(&e.mock).remove(0);
    assert_eq!(sent["commentary"], "Read this");
    assert_eq!(sent["reshareContext"]["parent"], original);
    e.mock.clear();

    let bare = e.publish("linkedin", &mention(&first)).await;
    let target = published(&bare).clone();
    assert_eq!(target["share"], "quote");
    assert_ne!(target["remote_id"], original);
    let sent = linkedin_posts(&e.mock).remove(0);
    assert_eq!(sent["commentary"], "");
    assert_eq!(sent["reshareContext"]["parent"], original);

    // Taking the reshare down deletes the reshare alone.
    e.mock.clear();
    e.take_down(&bare).await;
    let calls = e.mock.calls.lock().unwrap().clone();
    let id = target["remote_id"].as_str().unwrap().replace(':', "%3A");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].1, format!("/rest/posts/{id}"));
}

#[tokio::test]
#[serial]
async fn a_refused_linkedin_reshare_keeps_the_text_and_posts_nothing_without_one() {
    let e = env_more().await;
    let first = e.publish("linkedin", "the original").await;
    *e.mock.reshare_status.lock().unwrap() = 422;
    e.mock.clear();

    let post = e
        .publish("linkedin", &format!("Read this {}", mention(&first)))
        .await;
    assert_eq!(published(&post)["share"], Value::Null);
    let sent = linkedin_posts(&e.mock);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1]["reshareContext"].is_null());
    assert_eq!(sent[1]["commentary"], "Read this");
    e.mock.clear();

    let bare = e.publish("linkedin", &mention(&first)).await;
    assert_eq!(bare["status"], "failed", "{bare}");
    let why = bare["targets"][0]["error"].as_str().unwrap();
    assert!(why.contains("Cannot reshare"), "{why}");
    assert_eq!(linkedin_posts(&e.mock).len(), 1);
}

#[tokio::test]
#[serial]
async fn a_linkedin_post_with_media_is_not_a_reshare() {
    let e = env_more().await;
    let first = e.publish("linkedin", "the original").await;
    let res =
        e.s.post("/v1/uploads")
            .add_header("origin", WEB)
            .add_header("cookie", e.cookie.clone())
            .content_type("application/octet-stream")
            .bytes(b"\x89PNG\r\n\x1a\n0000".to_vec().into())
            .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let url = res.json::<Value>()["url"].clone();
    e.mock.clear();
    let res = e
        .request(
            Method::POST,
            "/v1/posts",
            json!({"platform": "linkedin", "body": mention(&first), "media": [url],
                "social_set_id": e.set, "scheduled_at": "2020-01-01T00:00:00Z"}),
        )
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let id = res.json::<Value>()["id"].as_str().unwrap().to_owned();
    publish::tick(&e.state).await.unwrap();
    assert_eq!(published(&e.post(&id).await)["share"], Value::Null);
    let sent = linkedin_posts(&e.mock).remove(0);
    assert!(sent["reshareContext"].is_null(), "{sent}");
    assert_eq!(sent["content"]["media"]["id"], "urn:li:image:1");
}

#[tokio::test]
#[serial]
async fn facebook_and_telegram_add_the_originals_link() {
    let e = env_more().await;
    for platform in ["facebook", "telegram"] {
        let first = e.publish(platform, "the original").await;
        let link = published(&first)["remote_url"].as_str().unwrap().to_owned();
        let sent = |mock: &Mock| match platform {
            "facebook" => facebook_messages(mock),
            _ => telegram_texts(mock),
        };
        e.mock.clear();

        let with = e
            .publish(platform, &format!("Read this {}", mention(&first)))
            .await;
        assert_eq!(published(&with)["share"], Value::Null);
        assert_eq!(sent(&e.mock), [format!("Read this\n\n{link}")]);
        e.mock.clear();

        let bare = e.publish(platform, &mention(&first)).await;
        assert_eq!(published(&bare)["share"], Value::Null);
        assert_eq!(sent(&e.mock), std::slice::from_ref(&link));

        // Taking it down takes down the new post alone.
        e.mock.clear();
        e.take_down(&bare).await;
        assert_eq!(e.mock.count(), 1, "{platform}");
        let original = e.post(first["id"].as_str().unwrap()).await;
        assert_eq!(original["status"], "published");
    }
}

#[tokio::test]
#[serial]
async fn a_private_telegram_channel_has_no_link_so_the_mention_is_removed() {
    let e = env_more().await;
    let first = e.publish("telegram", "the original").await;
    e.sql(&format!(
        "UPDATE social_accounts SET handle = NULL WHERE team_id = '{}' AND provider = 'telegram'",
        e.team
    ))
    .await;
    e.mock.clear();
    let with = e
        .publish("telegram", &format!("Read this {}", mention(&first)))
        .await;
    published(&with);
    assert_eq!(telegram_texts(&e.mock), ["Read this"]);

    e.mock.clear();
    let bare = e.publish("telegram", &mention(&first)).await;
    assert_eq!(bare["status"], "failed", "{bare}");
    let why = bare["targets"][0]["error"].as_str().unwrap();
    assert!(why.contains("no public link"), "{why}");
    assert_eq!(e.mock.count(), 0);
}

#[tokio::test]
#[serial]
async fn a_facebook_mention_with_an_unknown_outcome_is_left_to_a_person() {
    let e = env_more().await;
    let first = e.publish("facebook", "the original").await;
    let with = e
        .publish("facebook", &format!("Read this {}", mention(&first)))
        .await;
    let id = published(&with)["id"].as_str().unwrap().to_owned();
    let error = "Timed out; it may have posted, check the account.";
    e.sql(&format!(
        "UPDATE post_targets SET status = 'failed', error = '{error}', remote_id = NULL, \
         updated_at = now() - interval '1 hour' WHERE id = '{id}'"
    ))
    .await;
    e.mock.clear();
    app::jobs::unknown_outcome::tick(&e.state).await.unwrap();
    assert_eq!(e.mock.count(), 0);
}

#[tokio::test]
#[serial]
async fn the_added_link_counts_toward_the_length() {
    let e = env_more().await;
    let first = e.publish("telegram", "the original").await;
    let long = format!("{} {}", "a".repeat(4090), mention(&first));
    let res = e.save("telegram", &long).await;
    assert_eq!(res.status_code(), 422, "{}", res.text());
    assert_eq!(res.json::<Value>()["error"], "too_long", "{}", res.text());
}
