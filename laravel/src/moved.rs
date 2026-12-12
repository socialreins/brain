//! The routes that Laravel answers. Everything not listed here goes to the old router.
//!
//! No session, no CSRF check and no `/api` prefix: these are brain's own paths, with brain's own
//! JSON shapes (`routing.routes`, not `web` or `api`).
use laravel::db;
use laravel::prelude::*;
use laravel::routing::Router;
use serde_json::{Value, json};
use socialreins_brain::state::AppState;

/// Every path Laravel answers, in the front router (`app::compose`). Keep it in step with `routes`.
pub const PATHS: &[&str] = &["/health", "/version"];

pub fn routes(route: &mut Router) {
    route.get("/health", health);
    route.get("/version", version);
}

/// Up only while Postgres answers a query, as before; the query now goes through Laravel's own
/// database layer, so the new connection is proved by the monitor too.
async fn health() -> (StatusCode, Json<Value>) {
    match db::query!("SELECT 1").scalar::<i32>().await {
        Ok(_) => (StatusCode::OK, Json(json!({"status": "ok"}))),
        Err(e) => {
            tracing::error!(error = %e, "health check: database query failed");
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
