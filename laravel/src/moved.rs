//! The routes that Laravel answers. Everything not listed here goes to the old router.
//!
//! No session, no CSRF check and no `/api` prefix: these are brain's own paths, with brain's own
//! JSON shapes (`routing.routes`, not `web` or `api`). The handlers use brain's own database pool
//! (`AppState`), as the old ones did, so a dead database is still a 503 and the old tests apply.
use std::time::Duration;

use laravel::prelude::*;
use laravel::routing::Router;
use sea_orm::ConnectionTrait;
use serde_json::{Value, json};
use socialreins_brain::state::AppState;

/// Every path Laravel answers, in the front router (`app::compose`). Keep it in step with `routes`.
pub const PATHS: &[&str] = &["/health", "/version", "/robots.txt"];

pub fn routes(route: &mut Router) {
    route.get("/health", health);
    route.get("/version", version);
    route.get("/robots.txt", robots);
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
