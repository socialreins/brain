//! MCP sign-in with OAuth (`mcp::oauth`) against a real Postgres at `DATABASE_URL` (see README).
#[path = "support/sql.rs"]
mod sql;
use app::database::{ConnectionTrait, DatabaseConnection};
use app::{config::Config, connect, state::AppState};
use axum_test::TestServer;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use serial_test::serial;
use socialreins_core::token;

const WEB: &str = "http://localhost:3000";
const REDIRECT: &str = "https://claude.ai/api/mcp/auth_callback";

async fn server() -> (TestServer, DatabaseConnection) {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let db = connect(&config).await.expect("database reachable");
    let app = app::bootstrap::front_blocking(AppState::new(db.clone(), &config), &config);
    (TestServer::new(app), db)
}

/// A new account signed in by link: its `sr_session=...` cookie (it owns a team of its own).
async fn signed_in(s: &TestServer, db: &DatabaseConnection) -> String {
    let email = format!("{}@example.com", uuid::Uuid::now_v7().simple());
    let secret = token::new();
    sql::magic_link(db, &secret, &email, None, 15 * 60).await;
    let b = token::new().into_bytes();
    let res = s
        .post("/auth/magic")
        .add_header("origin", "http://localhost:8080")
        .add_header("x-forwarded-for", format!("10.{}.{}.{}", b[0], b[1], b[2]))
        .form(&[("token", secret.as_str())])
        .await;
    let cookie = res.header("set-cookie");
    cookie
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

/// A PKCE pair: (verifier, S256 challenge).
fn pkce() -> (String, String) {
    let verifier = format!("{}{}", token::new(), "-._~");
    let challenge = URL_SAFE_NO_PAD.encode(token::sha256(verifier.as_bytes()));
    (verifier, challenge)
}

async fn register(s: &TestServer, name: &str) -> String {
    let res = s
        .post("/oauth/register")
        .json(&json!({"client_name": name, "redirect_uris": [REDIRECT]}))
        .await;
    assert_eq!(res.status_code(), 201, "{}", res.text());
    let body = res.json::<Value>();
    assert_eq!(body["token_endpoint_auth_method"], "none");
    body["client_id"].as_str().unwrap().to_owned()
}

/// The consent page's answer; the JSON brain gives back and its status.
async fn decide(s: &TestServer, cookie: &str, body: Value) -> (u16, Value) {
    let res = s
        .post("/oauth/authorize")
        .add_header("origin", WEB)
        .add_header("cookie", cookie.to_owned())
        .json(&body)
        .await;
    (res.status_code().as_u16(), res.json())
}

fn query_of(url: &str) -> Vec<(String, String)> {
    let u = reqwest::Url::parse(url).unwrap();
    u.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn param(url: &str, key: &str) -> Option<String> {
    query_of(url)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

async fn trade(s: &TestServer, client: &str, code: &str, verifier: &str) -> (u16, Value) {
    let res = s
        .post("/oauth/token")
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", REDIRECT),
            ("client_id", client),
            ("code_verifier", verifier),
        ])
        .await;
    (res.status_code().as_u16(), res.json())
}

async fn tools_list(s: &TestServer, secret: Option<&str>) -> axum_test::TestResponse {
    let mut r = s
        .post("/mcp")
        .add_header("accept", "application/json, text/event-stream")
        .add_header("mcp-protocol-version", "2025-11-25");
    if let Some(t) = secret {
        r = r.add_header("authorization", format!("Bearer {t}"));
    }
    r.json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}))
        .await
}

#[tokio::test]
#[serial]
async fn the_401_of_mcp_points_at_metadata_that_names_the_consent_page() {
    let (s, _) = server().await;
    let res = tools_list(&s, None).await;
    assert_eq!(res.status_code(), 401);
    let www = res.header("www-authenticate").to_str().unwrap().to_owned();
    assert!(
        www.starts_with("Bearer resource_metadata=\"")
            && www.ends_with("/.well-known/oauth-protected-resource/mcp\""),
        "{www}"
    );
    let res = s.get("/.well-known/oauth-protected-resource/mcp").await;
    res.assert_status_ok();
    let meta = res.json::<Value>();
    assert!(meta["resource"].as_str().unwrap().ends_with("/mcp"));
    let issuer = meta["authorization_servers"][0]
        .as_str()
        .unwrap()
        .to_owned();
    let res = s.get("/.well-known/oauth-authorization-server").await;
    res.assert_status_ok();
    let server = res.json::<Value>();
    assert_eq!(server["issuer"], issuer);
    assert!(server["authorization_endpoint"]
        .as_str()
        .unwrap()
        .ends_with("/oauth/authorize"));
    assert_eq!(server["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(
        server["token_endpoint_auth_methods_supported"],
        json!(["none"])
    );
    // The protected resource metadata is also at the root path.
    s.get("/.well-known/oauth-protected-resource")
        .await
        .assert_status_ok();
}

#[tokio::test]
#[serial]
async fn a_client_signs_in_once_and_gets_an_api_token_named_after_it() {
    let (s, db) = server().await;
    let cookie = signed_in(&s, &db).await;
    let client = register(&s, "Claude").await;
    let res = s
        .get(&format!("/oauth/clients/{client}"))
        .add_query_param("redirect_uri", REDIRECT)
        .await;
    res.assert_status_ok();
    assert_eq!(res.json::<Value>()["name"], "Claude");
    let (verifier, challenge) = pkce();
    let (status, body) = decide(
        &s,
        &cookie,
        json!({"client_id": client, "redirect_uri": REDIRECT, "allow": true,
               "code_challenge": challenge, "code_challenge_method": "S256",
               "state": "xyz", "resource": "http://localhost:8080/mcp"}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let to = body["redirect_to"].as_str().unwrap();
    assert!(to.starts_with(REDIRECT), "{to}");
    assert_eq!(param(to, "state").as_deref(), Some("xyz"));
    assert!(param(to, "iss").is_some());
    let code = param(to, "code").unwrap();
    // A wrong verifier spends the code, as the spec asks: nobody can try again with it.
    let (status, body) = trade(&s, &client, &code, &pkce().0).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("invalid_grant"))
    );
    let (status, _) = trade(&s, &client, &code, &verifier).await;
    assert_eq!(status, 400, "a code works once");

    let (verifier, challenge) = pkce();
    let (_, body) = decide(
        &s,
        &cookie,
        json!({"client_id": client, "redirect_uri": REDIRECT, "allow": true,
               "code_challenge": challenge, "code_challenge_method": "S256"}),
    )
    .await;
    let code = param(body["redirect_to"].as_str().unwrap(), "code").unwrap();
    let (status, body) = trade(&s, &client, &code, &verifier).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["token_type"], "Bearer");
    assert_eq!(body["scope"], "read write");
    let secret = body["access_token"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("sr_team_live_"));
    let res = tools_list(&s, Some(&secret)).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    // It is one of the team's API tokens, so it is listed and revoked like the others.
    let res = s
        .get("/v1/api-tokens")
        .add_header("cookie", cookie.clone())
        .await;
    let tokens = res.json::<Value>();
    let t = tokens
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Claude (MCP)")
        .expect("the token is listed")
        .clone();
    assert_eq!(t["read_only"], false);
    assert_eq!(t["inbox"], false);
    let (status, _) = trade(&s, &client, &code, &verifier).await;
    assert_eq!(status, 400, "the code is spent");
    let id = t["id"].as_str().unwrap();
    s.delete(&format!("/v1/api-tokens/{id}"))
        .add_header("origin", WEB)
        .add_header("cookie", cookie)
        .await;
    assert_eq!(tools_list(&s, Some(&secret)).await.status_code(), 401);
}

#[tokio::test]
#[serial]
async fn read_only_consent_makes_a_read_only_token() {
    let (s, db) = server().await;
    let cookie = signed_in(&s, &db).await;
    let client = register(&s, "ChatGPT").await;
    let (verifier, challenge) = pkce();
    let (_, body) = decide(
        &s,
        &cookie,
        json!({"client_id": client, "redirect_uri": REDIRECT, "allow": true, "read_only": true,
               "inbox": true, "code_challenge": challenge, "code_challenge_method": "S256"}),
    )
    .await;
    let code = param(body["redirect_to"].as_str().unwrap(), "code").unwrap();
    let (status, body) = trade(&s, &client, &code, &verifier).await;
    assert_eq!((status, body["scope"].as_str()), (200, Some("read")));
    let tokens = s
        .get("/v1/api-tokens")
        .add_header("cookie", cookie)
        .await
        .json::<Value>();
    let t = tokens
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "ChatGPT (MCP)")
        .unwrap()
        .clone();
    assert_eq!(t["read_only"], true);
    assert_eq!(t["inbox"], true);
}

#[tokio::test]
#[serial]
async fn deny_sends_access_denied_and_bad_requests_are_refused() {
    let (s, db) = server().await;
    let cookie = signed_in(&s, &db).await;
    let client = register(&s, "Some app").await;
    let (status, body) = decide(
        &s,
        &cookie,
        json!({"client_id": client, "redirect_uri": REDIRECT, "allow": false, "state": "s1"}),
    )
    .await;
    assert_eq!(status, 200);
    let to = body["redirect_to"].as_str().unwrap();
    assert_eq!(param(to, "error").as_deref(), Some("access_denied"));
    assert_eq!(param(to, "state").as_deref(), Some("s1"));
    assert!(param(to, "code").is_none());

    let (_, challenge) = pkce();
    let base = json!({"client_id": client, "redirect_uri": REDIRECT, "allow": true,
                      "code_challenge": challenge, "code_challenge_method": "S256"});
    let with = |k: &str, v: Value| {
        let mut b = base.clone();
        b[k] = v;
        b
    };
    for (body, want) in [
        (
            with("redirect_uri", json!("https://evil.example/cb")),
            (422, "invalid_redirect_uri"),
        ),
        (
            with("code_challenge_method", json!("plain")),
            (422, "invalid_code_challenge"),
        ),
        (
            with("code_challenge", json!("short")),
            (422, "invalid_code_challenge"),
        ),
        (
            with("resource", json!("https://elsewhere.example/mcp")),
            (422, "invalid_resource"),
        ),
        (
            with("client_id", json!(uuid::Uuid::now_v7())),
            (404, "not_found"),
        ),
    ] {
        let (status, got) = decide(&s, &cookie, body).await;
        assert_eq!((status, got["error"].as_str().unwrap()), want);
    }
    // A redirect the client never registered is not followed even to deny.
    let (status, _) = decide(
        &s,
        &cookie,
        json!({"client_id": client, "redirect_uri": "https://evil.example/cb", "allow": false}),
    )
    .await;
    assert_eq!(status, 422);
    // Another site cannot drive a signed-in browser.
    let res = s
        .post("/oauth/authorize")
        .add_header("origin", "https://evil.example")
        .add_header("cookie", cookie.clone())
        .json(&base)
        .await;
    assert_eq!(res.status_code(), 403);
    // A session older than 10 minutes must sign in again, as for making a token by hand.
    db.execute_unprepared("UPDATE sessions SET created_at = now() - interval '1 hour'")
        .await
        .unwrap();
    let (status, got) = decide(&s, &cookie, base).await;
    assert_eq!(
        (status, got["error"].as_str()),
        (403, Some("reauth_required"))
    );
}

#[tokio::test]
#[serial]
async fn registration_takes_only_safe_redirects_and_public_clients() {
    let (s, _) = server().await;
    for body in [
        json!({"client_name": "x", "redirect_uris": []}),
        json!({"client_name": "x", "redirect_uris": ["http://evil.example/cb"]}),
        json!({"client_name": "x", "redirect_uris": ["javascript:alert(1)"]}),
        json!({"client_name": "x", "redirect_uris": [REDIRECT],
               "token_endpoint_auth_method": "client_secret_basic"}),
    ] {
        let res = s.post("/oauth/register").json(&body).await;
        assert_eq!(res.status_code(), 400, "{body}");
    }
    let res = s
        .post("/oauth/register")
        .json(&json!({"redirect_uris": ["http://127.0.0.1:33418/callback"]}))
        .await;
    assert_eq!(res.status_code(), 201);
    assert_eq!(res.json::<Value>()["client_name"], "MCP client");
    let res = s
        .post("/oauth/token")
        .form(&[("grant_type", "client_credentials")])
        .await;
    assert_eq!(res.status_code(), 400);
    assert_eq!(res.json::<Value>()["error"], "unsupported_grant_type");
}

#[tokio::test]
#[serial]
async fn the_openai_plugin_domain_challenge_is_plain_text() {
    let (s, _) = server().await;
    let res = s.get("/.well-known/openai-apps-challenge").await;
    assert_eq!(res.status_code(), 200);
    assert!(res
        .header("content-type")
        .to_str()
        .unwrap()
        .starts_with("text/plain"));
    assert_eq!(
        res.text(),
        app::http::handlers::mcp_oauth::OPENAI_APPS_CHALLENGE
    );
}

#[tokio::test]
#[serial]
async fn a_signed_in_app_loses_access_after_90_days_without_use() {
    let (s, db) = server().await;
    let cookie = signed_in(&s, &db).await;
    let client = register(&s, "Quiet app").await;
    let (verifier, challenge) = pkce();
    let (_, body) = decide(
        &s,
        &cookie,
        json!({"client_id": client, "redirect_uri": REDIRECT, "allow": true,
               "code_challenge": challenge, "code_challenge_method": "S256"}),
    )
    .await;
    let code = param(body["redirect_to"].as_str().unwrap(), "code").unwrap();
    let (_, body) = trade(&s, &client, &code, &verifier).await;
    let secret = body["access_token"].as_str().unwrap().to_owned();
    let hash = token::hash(&secret);
    let set = |ends: &str| {
        format!("UPDATE api_tokens SET last_used_at = now() - interval '1 day', expires_at = now() + interval '{ends}' WHERE token_hash = '{hash}'")
    };
    let days = async || {
        let tokens = s
            .get("/v1/api-tokens")
            .add_header("cookie", cookie.clone())
            .await
            .json::<Value>();
        let ends = tokens[0]["expires_at"]
            .as_str()
            .expect("it ends")
            .to_owned();
        let ends = chrono::DateTime::parse_from_rfc3339(&ends).unwrap();
        (ends.to_utc() - chrono::Utc::now()).num_hours()
    };
    assert!((89 * 24..=90 * 24).contains(&days().await));
    // A use on its last day gives it 90 more.
    db.execute_unprepared(&set("1 hour")).await.unwrap();
    assert_eq!(tools_list(&s, Some(&secret)).await.status_code(), 200);
    assert!((89 * 24..=90 * 24).contains(&days().await));
    // Past its end it is refused, and the refusal does not bring it back.
    db.execute_unprepared(&set("-1 hour")).await.unwrap();
    assert_eq!(tools_list(&s, Some(&secret)).await.status_code(), 401);
    assert_eq!(tools_list(&s, Some(&secret)).await.status_code(), 401);
}
