//! `POST /v1/ai/compose` against a mock model: the team key goes first, our key keeps to the
//! daily cap, a person gets 10 calls in 10 minutes, and only a failed call is given back.
//! Needs `DATABASE_URL` like the request tests.
use std::sync::{Arc, Mutex};

use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
use axum_test::TestServer;
use chrono::{Duration, Utc};
use sea_orm::{ActiveValue::Set, EntityTrait};
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_brain::{config::Config, connect, models::magic_links, state::AppState};
use socialreins_core::token;
use uuid::Uuid;

const WEB: &str = "http://localhost:3000";
const TEAM_KEY: &str = "sk-ant-api03-teamteamteamteamteamteam";

/// What the model answers next ("500": an error), and the keys it was called with.
#[derive(Default)]
struct Model {
    answer: Mutex<String>,
    keys: Mutex<Vec<String>>,
}

async fn messages(
    State(m): State<Arc<Model>>,
    headers: HeaderMap,
    Json(_): Json<Value>,
) -> (axum::http::StatusCode, Json<Value>) {
    let key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    m.keys.lock().unwrap().push(key.to_owned());
    let text = m.answer.lock().unwrap().clone();
    if text == "500" {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"type": "error"})),
        );
    }
    (
        axum::http::StatusCode::OK,
        Json(json!({"content": [{"type": "text", "text": text}]})),
    )
}

struct Env {
    s: TestServer,
    cookie: String,
    model: Arc<Model>,
}

async fn env(own_key: Option<&str>, daily_cap: i64) -> Env {
    let model = Arc::new(Model::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1/messages", post(messages))
        .with_state(model.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.trust_proxy = true;
    config.billing_enabled = false;
    config.ai.own_key = own_key.map(Into::into);
    config.ai.daily_cap = daily_cap;
    config.ai.anthropic_url = base;
    let db = connect(&config).await.expect("database reachable");
    let state = AppState::new(db.clone(), &config);
    let s = TestServer::new(socialreins_brain_laravel::app::front_blocking(
        state, &config,
    ));
    let secret = token::new();
    let b = token::new().into_bytes();
    let row = magic_links::ActiveModel {
        token_hash: Set(token::hash(&secret)),
        email: Set(format!("{}@example.com", Uuid::now_v7())),
        expires_at: Set((Utc::now() + Duration::minutes(15)).fixed_offset()),
        ..Default::default()
    };
    magic_links::Entity::insert(row)
        .exec_without_returning(&db)
        .await
        .unwrap();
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
    // AI is off until a team turns it on; these teams use ours (a saved key makes it their own).
    let team = s
        .get("/v1/team")
        .add_header("cookie", cookie.clone())
        .await
        .json::<Value>()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    sea_orm::ConnectionTrait::execute_unprepared(
        &db,
        &format!("INSERT INTO team_ai (team_id, source) VALUES ('{team}', 'ours')"),
    )
    .await
    .unwrap();
    Env { s, cookie, model }
}

impl Env {
    async fn compose(&self, body: Value) -> axum_test::TestResponse {
        self.s
            .post("/v1/ai/compose")
            .add_header("origin", WEB)
            .add_header("cookie", self.cookie.clone())
            .json(&body)
            .await
    }
    fn answer(&self, text: &str) {
        *self.model.answer.lock().unwrap() = text.to_owned();
    }
}

fn rewrite() -> Value {
    json!({"task": "rewrite", "text": "Launch day at shop.example",
        "platforms": [{"platform": "bluesky", "limit": 30}, {"platform": "linkedin", "limit": 3000}]})
}

#[tokio::test]
#[serial]
async fn the_team_key_writes_a_rewrite_per_network_within_its_limit() {
    let e = env(Some("sk-ant-api03-oursoursoursoursoursours"), 200).await;
    let put =
        e.s.put("/v1/team/ai-key")
            .add_header("origin", WEB)
            .add_header("cookie", e.cookie.clone())
            .json(&json!({"provider": "anthropic", "key": TEAM_KEY}))
            .await;
    put.assert_status_ok();
    e.answer(r#"{"bluesky": "Launch day! shop.example", "linkedin": "Today we launch. Details at evil.com"}"#);
    let res = e.compose(rewrite()).await;
    res.assert_status_ok();
    let body: Value = res.json();
    assert_eq!(
        body["suggestions"],
        json!([{"platform": "bluesky", "text": "Launch day! shop.example"}])
    );
    assert_eq!(
        body["dropped"],
        json!(["linkedin"]),
        "a link the draft does not hold"
    );
    assert_eq!(body["provider"], "anthropic");
    assert_eq!(e.model.keys.lock().unwrap().as_slice(), [TEAM_KEY]);

    e.answer(r##"{"suggestions": ["#launch", "#Launch", "spring sale", "#shop"]}"##);
    let res = e
        .compose(json!({"task": "hashtags", "text": "Launch day"}))
        .await;
    assert_eq!(
        res.json::<Value>()["suggestions"][0]["text"],
        "#launch #shop"
    );
}

#[tokio::test]
#[serial]
async fn a_bad_body_is_refused_before_any_call() {
    let e = env(Some("sk-ant-api03-oursoursoursoursoursours"), 200).await;
    for (body, code) in [
        (json!({"task": "poem", "text": "x"}), "invalid_task"),
        (json!({"task": "ideas", "text": "  "}), "invalid_text"),
        (
            json!({"task": "ideas", "text": "x".repeat(5001)}),
            "invalid_text",
        ),
        (json!({"task": "rewrite", "text": "x"}), "invalid_platforms"),
        (
            json!({"task": "rewrite", "text": "x", "platforms": [{"platform": "myspace", "limit": 10}]}),
            "invalid_platforms",
        ),
        (
            json!({"task": "rewrite", "text": "x", "platforms": [{"platform": "x", "limit": 0}]}),
            "invalid_platforms",
        ),
        (
            json!({"task": "rewrite", "text": "x", "platforms": [{"platform": "x", "limit": 280}, {"platform": "x", "limit": 280}]}),
            "invalid_platforms",
        ),
    ] {
        let res = e.compose(body).await;
        assert_eq!(res.status_code(), 422);
        assert_eq!(res.json::<Value>()["error"], code);
    }
    assert!(e.model.keys.lock().unwrap().is_empty());
    let foreign =
        e.s.post("/v1/ai/compose")
            .add_header("origin", "https://evil.example")
            .add_header("cookie", e.cookie.clone())
            .json(&json!({"task": "ideas", "text": "x"}))
            .await;
    assert_eq!(foreign.status_code(), 403);
}

#[tokio::test]
#[serial]
async fn our_key_keeps_to_the_daily_cap_and_only_a_failed_call_is_given_back() {
    let e = env(Some("sk-ant-api03-oursoursoursoursoursours"), 1).await;
    let ideas = json!({"task": "ideas", "text": "Spring sale", "platforms": [{"platform": "x", "limit": 280}]});
    e.answer("500");
    assert_eq!(
        e.compose(ideas.clone()).await.json::<Value>()["error"],
        "ai_failed"
    );
    // The failed call came back, so the one call of the day is still there.
    e.answer(r#"{"suggestions": ["Spring sale starts today", "Our spring sale is on"]}"#);
    let res = e.compose(ideas.clone()).await;
    res.assert_status_ok();
    assert_eq!(
        res.json::<Value>()["suggestions"].as_array().unwrap().len(),
        2
    );
    let res = e.compose(ideas.clone()).await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "ai_daily_cap");
}

#[tokio::test]
#[serial]
async fn no_key_anywhere_and_the_ten_minute_limit_are_said() {
    let e = env(None, 200).await;
    let ideas = json!({"task": "ideas", "text": "Spring sale"});
    assert_eq!(
        e.compose(ideas.clone()).await.json::<Value>()["error"],
        "no_ai_key"
    );
    for _ in 0..9 {
        e.compose(ideas.clone()).await;
    }
    let res = e.compose(ideas).await;
    assert_eq!(res.status_code(), 429);
    assert_eq!(res.json::<Value>()["error"], "rate_limited");
}

#[tokio::test]
#[serial]
async fn an_answer_the_limits_drop_is_still_paid() {
    let e = env(Some("sk-ant-api03-oursoursoursoursoursours"), 1).await;
    let tiny = json!({"task": "ideas", "text": "Spring sale", "platforms": [{"platform": "x", "limit": 1}]});
    e.answer(r#"{"suggestions": ["Far too long"]}"#);
    assert_eq!(e.compose(tiny.clone()).await.status_code(), 502);
    assert_eq!(
        e.compose(tiny).await.json::<Value>()["error"],
        "ai_daily_cap"
    );
}

#[tokio::test]
#[serial]
async fn a_long_limit_is_held_to_5000_not_refused() {
    let e = env(Some("sk-ant-api03-oursoursoursoursoursours"), 200).await;
    e.answer(r#"{"facebook": "Spring sale on Facebook", "x": "Spring sale on X"}"#);
    let res = e
        .compose(json!({"task": "rewrite", "text": "Spring sale",
            "platforms": [{"platform": "facebook", "limit": 63206}, {"platform": "x", "limit": 25000}]}))
        .await;
    res.assert_status_ok();
    assert_eq!(
        res.json::<Value>()["suggestions"].as_array().unwrap().len(),
        2
    );
}

#[tokio::test]
#[serial]
async fn a_team_with_ai_off_gets_no_writing_help() {
    let e = env(Some("sk-ant-api03-oursoursoursoursoursours"), 200).await;
    let off =
        e.s.put("/v1/team/ai")
            .add_header("origin", WEB)
            .add_header("cookie", e.cookie.clone())
            .json(&json!({"source": "off", "features": {"comment_replies": {"mode": "off"}}}))
            .await;
    off.assert_status_ok();
    e.answer(r#"{"bluesky": "Launch day!", "linkedin": "Launch day!"}"#);
    let res = e.compose(rewrite()).await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(res.json::<Value>()["error"], "ai_off");
}
