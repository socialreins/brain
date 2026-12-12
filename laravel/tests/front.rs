//! The front router: moved paths are answered by Laravel (through its own database layer), every
//! other path by the old brain router, unchanged. Needs the test database (`DATABASE_URL`) and
//! `ENCRYPTION_KEY`, as brain's own tests do.
use std::time::Duration;

use axum_test::TestServer;
use socialreins_brain::{config::Config, connect_when_ready, controllers, state::AppState};
use socialreins_brain_laravel::app;

async fn server() -> TestServer {
    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let state = AppState::new(db, &config);
    let old = controllers::router(state.clone(), &config);
    let laravel = app::configure(state.clone(), &config.brain_url)
        .with_env(
            "DB_URL",
            std::env::var("DATABASE_URL").expect("DATABASE_URL"),
        )
        .create();
    laravel.boot().await.expect("laravel boots");
    TestServer::new(app::compose(old, laravel.into_router(), state))
}

#[tokio::test]
async fn moved_paths_are_answered_by_laravel_and_the_rest_by_the_old_router() {
    let s = server().await;
    let health = s.get("/health").await;
    health.assert_status_ok();
    health.assert_json(&serde_json::json!({"status": "ok"}));
    let version = s.get("/version").await;
    version.assert_status_ok();
    assert!(version.json::<serde_json::Value>()["commit"].is_string());
    // Not moved: the old router answers, with its own 401 and its own 404.
    assert_eq!(s.get("/v1/me").await.status_code(), 401);
    assert_eq!(s.get("/nope").await.status_code(), 404);
    s.get("/robots.txt").await.assert_status_ok();
}

/// Laravel puts an `x-request-id` on every answer it gives; the old router never does. So the header
/// says which of the two answered, and the routes moved so far must carry it.
#[tokio::test]
async fn the_moved_routes_are_answered_by_laravel() {
    let s = server().await;
    for (path, status) in [
        ("/health", 200),
        ("/version", 200),
        ("/robots.txt", 200),
        ("/favicon.ico", 200),
        ("/icon.svg", 200),
        ("/openapi.json", 200),
        ("/v1/waitlist/count", 200),
        // The old extractor runs from Laravel: no session is brain's own 401.
        ("/auth/me", 401),
        ("/v1/me", 401),
        ("/v1/teams", 401),
        ("/v1/team", 401),
        ("/v1/team/members", 401),
        ("/v1/team/invitations", 401),
        ("/v1/team/billing", 401),
        ("/v1/team/credits", 401),
        ("/v1/api-tokens", 401),
    ] {
        let res = s.get(path).await;
        assert_eq!(res.status_code(), status, "{path}");
        assert!(
            res.headers().get("x-request-id").is_some(),
            "{path} was answered by the old router"
        );
    }
    // Not moved yet: still the old router.
    assert!(
        s.get("/v1/posts")
            .await
            .headers()
            .get("x-request-id")
            .is_none()
    );
    // A route moves per method: PATCH /auth/me is still the old router's.
    let patch = s.patch("/auth/me").await;
    // The old route asks for the web app's origin before it asks who is signed in.
    assert_eq!(patch.status_code(), 403);
    assert!(patch.headers().get("x-request-id").is_none());
}

/// brain answers whatever name it is reached by: Railway's health check (`healthcheck.railway.app`),
/// the web app over the private network, a self-hoster's own address or a bare IP. Laravel's own
/// host check (a 400 in production) must not apply to the paths it answers.
#[tokio::test]
async fn laravel_paths_answer_to_any_host_in_production() {
    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let state = AppState::new(db, &config);
    let old = controllers::router(state.clone(), &config);
    let laravel = app::configure(state.clone(), "https://brain.socialreins.com")
        .with_env("APP_ENV", "production")
        .create();
    laravel.boot().await.expect("laravel boots");
    let s = TestServer::new(app::compose(old, laravel.into_router(), state));
    for host in [
        "brain.socialreins.com",
        "healthcheck.railway.app",
        "brain.railway.internal:8080",
        "127.0.0.1:8080",
        "brain.example.org",
    ] {
        for path in ["/health", "/version", "/robots.txt"] {
            let res = s.get(path).add_header("host", host).await;
            assert_eq!(res.status_code(), 200, "{path} for Host {host}");
        }
    }
}
