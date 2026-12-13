//! Laravel's own defaults must not change a request or an answer that brain's handlers were written
//! for: forwarded headers (every per-address limit reads them), body size, run time, response
//! headers and the shape of a panic's answer. Each test sends the request through Laravel's router,
//! to a route made for the test.
use std::time::Duration;

use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use axum_test::TestServer;
use socialreins_brain::{
    config::Config,
    connect_when_ready,
    controllers::table::{Flow, Route},
    state::AppState,
};
use socialreins_brain_laravel::app;

async fn state() -> (AppState, Config) {
    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    (AppState::new(db, &config), config)
}

/// The application as the front boots it, with the routes `routes` adds.
async fn laravel_with(routes: fn(&mut laravel::routing::Router)) -> TestServer {
    let (state, config) = state().await;
    let app = app::configure(state, &config.brain_url)
        .with_routing(move |routing, _| {
            routing.routes(routes);
        })
        .create();
    app.boot().await.expect("laravel boots");
    TestServer::new(app.into_router())
}

async fn forwarded(headers: HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("none")
        .to_owned()
}

/// Brain's `ClientIp` reads `X-Forwarded-For` (when `TRUST_PROXY` is on): Laravel must leave it,
/// from a real connection as production has them (the peer is the proxy).
#[tokio::test]
async fn forwarded_for_reaches_the_handler() {
    let (state, config) = state().await;
    let app = app::configure(state, &config.brain_url)
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/who", forwarded);
            });
        })
        .create();
    app.boot().await.expect("laravel boots");
    let s = TestServer::builder().http_transport().build(
        app.into_router()
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    );
    let res = s
        .get("/who")
        .add_header("x-forwarded-for", "203.0.113.9")
        .await;
    res.assert_text("203.0.113.9");
}

async fn size(request: Request) -> String {
    match to_bytes(request.into_body(), usize::MAX).await {
        Ok(body) => body.len().to_string(),
        Err(e) => format!("error: {e}"),
    }
}

/// Some routes take bodies of several MB (the contacts import: 4 MB; uploads: whole videos), each
/// with its own limit in `Route::call`. Laravel's default of 2 MB must not apply first.
#[tokio::test]
async fn bodies_over_2_mb_reach_the_handler() {
    let s = laravel_with(|route| {
        route.post("/size", size);
    })
    .await;
    let res = s
        .post("/size")
        .bytes(vec![b'x'; 5 * 1024 * 1024].into())
        .await;
    res.assert_status_ok();
    res.assert_text((5 * 1024 * 1024).to_string());
}

async fn slow() -> &'static str {
    tokio::time::sleep(Duration::from_secs(90)).await;
    "done"
}

/// Writing help from an AI model and a publish can run past Laravel's default of 30 seconds; the old
/// router never cut a handler off.
#[tokio::test]
async fn handlers_are_not_timed_out() {
    let s = laravel_with(|route| {
        route.get("/slow", slow);
    })
    .await;
    // The test clock runs ahead while the handler only sleeps.
    tokio::time::pause();
    let res = s.get("/slow").await;
    res.assert_status_ok();
    res.assert_text("done");
}

async fn plain() -> &'static str {
    "ok"
}

/// The old router sent no `X-Frame-Options` or `X-Content-Type-Options`, and no CORS headers of
/// Laravel's own: the headers are brain's (`controllers::wrap`).
#[tokio::test]
async fn laravel_adds_no_headers_of_its_own() {
    let s = laravel_with(|route| {
        route.get("/plain", plain);
    })
    .await;
    let res = s
        .get("/plain")
        .add_header("origin", "http://localhost:3000")
        .await;
    for name in [
        "x-frame-options",
        "x-content-type-options",
        "access-control-allow-origin",
        "access-control-allow-credentials",
        "vary",
    ] {
        assert!(res.maybe_header(name).is_none(), "{name} is Laravel's");
    }
}

async fn boom() -> &'static str {
    panic!("boom")
}

/// A handler that panics answers brain's own 500 JSON whichever flow it is on, so neither Laravel's
/// error page nor a dropped connection reaches the caller.
#[tokio::test]
async fn a_panicking_handler_answers_brains_500() {
    let (state, _) = state().await;
    for flow in [Flow::Plain { limit: 4096 }, Flow::V1 { limit: 4096 }] {
        let route = Route::get("/boom", flow, boom);
        let request = Request::get("/v1/boom")
            .body(Body::empty())
            .expect("request");
        let res: Response = route.call(state.clone(), request).await;
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR, "{flow:?}");
        let body = to_bytes(res.into_body(), usize::MAX).await.expect("body");
        assert_eq!(
            String::from_utf8_lossy(&body),
            r#"{"error":"internal_error"}"#,
            "{flow:?}"
        );
    }
}
