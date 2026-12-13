//! The front router answers every moved route as the old router does (decision 0049: "old and new
//! servers must give the same answers"). Each moved route is called on both with the same request,
//! signed out, with a bad API token and signed in, and the answers must match: status, content type
//! and body (ids and times masked). The old request suite (`tests/requests.rs`) proves what each
//! route does; this proves the move changed nothing a caller can see, for every route in the table.
use std::time::Duration;

use axum::http::Method;
use axum_test::{TestRequest, TestServer};
use chrono::Utc;
use regex::Regex;
use sea_orm::{ActiveValue::Set, DatabaseConnection, EntityTrait};
use serde_json::json;
use serial_test::serial;
use socialreins_brain::{
    config::Config, connect_when_ready, controllers, models::magic_links, state::AppState,
};
use socialreins_brain_laravel::{app, moved_routes};
use socialreins_core::token;

const WEB: &str = "http://localhost:3000";

struct Servers {
    old: TestServer,
    front: TestServer,
    db: DatabaseConnection,
}

async fn servers() -> Servers {
    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let old = TestServer::new(controllers::router(
        AppState::new(db.clone(), &config),
        &config,
    ));
    let front = TestServer::new(
        app::front(AppState::new(db.clone(), &config), &config)
            .await
            .expect("front router"),
    );
    Servers { old, front, db }
}

/// A new user's session cookie, signed in by magic link on `s`.
async fn signed_in(s: &TestServer, db: &DatabaseConnection) -> String {
    let secret = token::new();
    let row = magic_links::ActiveModel {
        token_hash: Set(token::hash(&secret)),
        email: Set(format!("{}@example.com", uuid::Uuid::now_v7())),
        expires_at: Set((Utc::now() + chrono::Duration::minutes(15)).fixed_offset()),
        ..Default::default()
    };
    magic_links::Entity::insert(row)
        .exec_without_returning(db)
        .await
        .expect("magic link");
    let res = s
        .post("/auth/magic")
        .add_header("origin", "http://localhost:8080")
        .form(&[("token", secret.as_str())])
        .await;
    assert_eq!(res.status_code(), 303, "sign in");
    res.header("set-cookie")
        .to_str()
        .expect("cookie")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_owned()
}

/// `path` with each `{name}` filled in: a UUID, or a plain word where the parameter is not an id.
fn fill(path: &str, with: &str) -> String {
    Regex::new(r"\{[^}]+\}")
        .expect("regex")
        .replace_all(path, with)
        .into_owned()
}

fn masked(text: &str) -> String {
    let uuid =
        Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").expect("regex");
    let time =
        Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|[+-]\d\d:\d\d)").expect("regex");
    // A new team's public code is random.
    let code = Regex::new(r#""code":"[a-z0-9]{6}""#).expect("regex");
    let text = code.replace_all(text, r#""code":"<code>""#);
    // Numbers that count up across the whole database (an inbox's number).
    // A passkey challenge and the user handle it names are random.
    let challenge = Regex::new(r#""challenge":"[^"]+""#).expect("regex");
    let text = challenge.replace_all(&text, r#""challenge":"<c>""#);
    let handle = Regex::new(r#""user":\{"id":"[^"]+""#).expect("regex");
    let text = handle.replace_all(&text, r#""user":{"id":"<h>""#);
    let number = Regex::new(r#""number":\d+"#).expect("regex");
    let text = number.replace_all(&text, r#""number":<n>"#);
    let text = uuid.replace_all(&text, "<uuid>");
    time.replace_all(&text, "<time>").into_owned()
}

/// Every response header but the ones that differ by nature: Laravel's request id (the sign that
/// Laravel answered), the time, and the length (a compressed body).
fn headers_of(res: &axum_test::TestResponse) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = res
        .headers()
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "x-request-id" | "date" | "content-length"))
        .map(|(name, value)| (name.to_string(), masked(value.to_str().unwrap_or("?"))))
        .collect();
    headers.sort();
    headers
}

fn call(
    s: &TestServer,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    bearer: bool,
) -> TestRequest {
    let method = Method::from_bytes(method.as_bytes()).expect("method");
    let writes = method != Method::GET;
    let mut req = s.method(method, path);
    if writes {
        req = req.add_header("origin", WEB).json(&json!({}));
    }
    if let Some(cookie) = cookie {
        req = req.add_header("cookie", cookie);
    }
    if bearer {
        req = req.add_header("authorization", "Bearer srk_not_a_token");
    }
    req
}

#[tokio::test]
#[serial]
async fn every_moved_route_answers_as_the_old_router_does() {
    let Servers { old, front, db } = servers().await;
    // The oldest account is an admin while nobody is named one (a fresh database in CI): a first user
    // takes that, so the two below are alike.
    signed_in(&old, &db).await;
    // One user on each server: signing in is rate limited, and a route that only reads (or fails
    // validation on the empty body) leaves them as they were.
    let (cookie_old, cookie_front) = (signed_in(&old, &db).await, signed_in(&front, &db).await);
    let mut compared = 0;
    // Signing out ends the signed-in user's session: it goes last.
    let mut routes = moved_routes();
    routes.sort_by_key(|(_, path)| *path == "/auth/logout");
    for (method, path) in routes {
        // A GET of /health or /version is the same too, but the version differs by build.
        if path == "/version" || path == "/openapi.json" {
            continue;
        }
        for with in [uuid::Uuid::now_v7().to_string(), "x".to_owned()] {
            let url = fill(path, &with);
            for variant in ["signed out", "bad token", "signed in"] {
                let signed = variant == "signed in";
                let (cookie_old, cookie_front) = (
                    signed.then_some(cookie_old.as_str()),
                    signed.then_some(cookie_front.as_str()),
                );
                let bearer = variant == "bad token";
                let a = call(&old, &method, &url, cookie_old, bearer).await;
                let b = call(&front, &method, &url, cookie_front, bearer).await;
                let what = format!("{method} {url} ({variant})");
                assert_eq!(
                    a.status_code(),
                    b.status_code(),
                    "{what}: status (old: {}, front: {})",
                    a.text(),
                    b.text()
                );
                assert_eq!(
                    a.maybe_header("content-type"),
                    b.maybe_header("content-type"),
                    "{what}: content type"
                );
                assert_eq!(masked(&a.text()), masked(&b.text()), "{what}: body");
                assert_eq!(headers_of(&a), headers_of(&b), "{what}: headers");
                assert!(
                    b.maybe_header("x-request-id").is_some(),
                    "{what}: the front router did not send it to Laravel"
                );
                compared += 1;
            }
        }
    }
    assert!(compared > 0);
}
