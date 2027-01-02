//! The routes that are about the service and not about a team: `/health`, `/version`, `/robots.txt`,
//! the two icons and `/openapi.json`.
use std::{sync::OnceLock, time::Duration};

use crate::database::ConnectionTrait;
use axum::http::header;
use laravel::prelude::*;
use serde_json::{json, Value};

use crate::state::AppState;

/// The SocialReins mark, so brain's own pages (the sign-in confirm page) show it in the tab.
const FAVICON_ICO: &[u8] = include_bytes!("../../../assets/favicon.ico");
const ICON_SVG: &[u8] = include_bytes!("../../../assets/icon.svg");

/// Longest the database may take to answer `/health`: a pool or database that is slower than
/// this is down as far as a monitor is concerned.
const DB_WAIT: Duration = Duration::from_secs(3);

/// Up only while Postgres answers a query, so an uptime monitor sees a dead database as 503.
pub async fn health(state: Inject<AppState>) -> (StatusCode, Json<Value>) {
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

/// The commit this build was made from and the release it belongs to (`dev` outside a release image).
pub async fn version(state: Inject<AppState>) -> Json<Value> {
    Json(json!({"commit": state.site.git_commit, "version": state.site.release}))
}

/// Which optional modules are on (`MODULES` or the switches in the admin console). Public, so
/// the web app can ask before anyone signs in.
pub async fn modules(state: Inject<AppState>) -> Json<Value> {
    let docs = state
        .settings
        .get("module.docs")
        .is_some_and(|(v, _)| v == "true");
    Json(json!({"billing": state.billing.on(), "docs": docs}))
}

/// brain is an API, never a page: no crawler should index any of it.
pub async fn robots() -> ([(&'static str, &'static str); 1], &'static str) {
    (
        [("content-type", "text/plain; charset=utf-8")],
        "User-agent: *\nDisallow: /\n",
    )
}

pub async fn favicon() -> Response {
    asset("image/x-icon", FAVICON_ICO)
}

pub async fn icon() -> Response {
    asset("image/svg+xml", ICON_SVG)
}

fn asset(content_type: &'static str, body: &'static [u8]) -> Response {
    Response::from_http(axum::response::IntoResponse::into_response((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )))
}

/// The document is built once: it only changes with a new build.
pub async fn openapi() -> Json<Value> {
    static DOC: OnceLock<Value> = OnceLock::new();
    Json(
        DOC.get_or_init(|| {
            serde_json::to_value(crate::http::openapi::openapi())
                .expect("the OpenAPI document is JSON")
        })
        .clone(),
    )
}
