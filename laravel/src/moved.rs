//! The routes that Laravel answers. Everything not listed here goes to the old router.
//!
//! No session, no CSRF check and no `/api` prefix: these are brain's own paths, with brain's own
//! JSON shapes (`routing.routes`, not `web` or `api`). The handlers use brain's own database pool
//! (`AppState`), as the old ones did, so a dead database is still a 503 and the old tests apply.
use std::{sync::OnceLock, time::Duration};

use crate::bridge::Old;
use laravel::http::HeaderMap;
use laravel::prelude::*;
use laravel::routing::Router;
use sea_orm::ConnectionTrait;
use serde_json::{Value, json};
use socialreins_brain::{
    controllers::{
        self,
        auth::{self, internal},
        teams::InTeam,
        waitlist,
    },
    state::AppState,
};

/// Every route Laravel answers, as (method, path), in the front router (`app::compose`): other
/// methods of the same path, and every other path, stay with the old router. Keep it in step with `routes`.
pub const ROUTES: &[(&str, &str)] = &[
    ("GET", "/health"),
    ("GET", "/version"),
    ("GET", "/robots.txt"),
    ("GET", "/favicon.ico"),
    ("GET", "/icon.svg"),
    ("GET", "/openapi.json"),
    ("GET", "/v1/waitlist/count"),
    ("GET", "/auth/me"),
];

pub fn routes(route: &mut Router) {
    route.get("/health", health);
    route.get("/version", version);
    route.get("/robots.txt", robots);
    route.get("/favicon.ico", favicon);
    route.get("/icon.svg", icon);
    route.get("/openapi.json", openapi);
    route.get("/v1/waitlist/count", waitlist_count);
    route.get("/auth/me", me);
}

/// The signed-in user, their current team and `is_admin`: the same answer as the old route (it is
/// the same function), and the old extractor's own `401`, `403` and `404`.
async fn me(state: Inject<AppState>, headers: HeaderMap, Old(team): Old<InTeam>) -> Response {
    old(auth::me_response(&state, &headers, &team).await)
}

/// The SocialReins mark, so brain's own pages show it in the tab.
async fn favicon() -> Response {
    asset("image/x-icon", controllers::health::FAVICON_ICO)
}

async fn icon() -> Response {
    asset("image/svg+xml", controllers::health::ICON_SVG)
}

/// An old handler's answer, as Laravel's `Response`: brain's own helpers keep their shapes.
fn old(response: impl axum::response::IntoResponse) -> Response {
    Response::from_http(response.into_response())
}

fn asset(content_type: &'static str, body: &'static [u8]) -> Response {
    old(controllers::health::asset(content_type, body))
}

/// The document is built once: it only changes with a new build.
async fn openapi() -> Json<Value> {
    static DOC: OnceLock<Value> = OnceLock::new();
    Json(
        DOC.get_or_init(|| {
            serde_json::to_value(controllers::openapi()).expect("the OpenAPI document is JSON")
        })
        .clone(),
    )
}

/// The waitlist's size for the landing page, from the same 30 second cache as before.
async fn waitlist_count(state: Inject<AppState>) -> Response {
    match waitlist::counted(&state).await {
        Ok(count) => Json(json!({ "count": count })).into_response(),
        Err(e) => old(internal(e, "waitlist count")),
    }
}

/// Longest the database may take to answer `/health`: a pool or database that is slower than
/// this is down as far as a monitor is concerned.
const DB_WAIT: Duration = Duration::from_secs(3);

/// Up only while Postgres answers a query, so an uptime monitor sees a dead database as 503.
async fn health(state: Inject<AppState>) -> (StatusCode, Json<Value>) {
    match tokio::time::timeout(DB_WAIT, state.db.execute_unprepared("SELECT 1")).await {
        Ok(Ok(_)) => (StatusCode::OK, Json(json!({"status": "ok"}))),
        Ok(Err(e)) => {
            tracing::error!(error = %e, "health check: database query failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"status": "error"})),
            )
        }
        Err(_) => {
            tracing::error!("health check: database did not answer in {DB_WAIT:?}");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"status": "error"})),
            )
        }
    }
}

async fn version(state: Inject<AppState>) -> Json<Value> {
    Json(json!({"commit": state.git_commit}))
}

/// brain is an API, never a page: no crawler should index any of it.
async fn robots() -> ([(&'static str, &'static str); 1], &'static str) {
    (
        [("content-type", "text/plain; charset=utf-8")],
        "User-agent: *\nDisallow: /\n",
    )
}
