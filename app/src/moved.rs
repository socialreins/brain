//! The routes Laravel answers: the few written by hand here, and the tables of the controllers.
//!
//! No session, no CSRF check and no `/api` prefix: these are brain's own paths, with brain's own
//! JSON shapes (`routing.routes`, not `web` or `api`). The handlers use brain's own database pool
//! (`AppState`), as the old ones did, so a dead database is still a 503 and the old tests apply.
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use crate::bridge::Old;
use crate::{
    controllers::{self, table},
    http::handlers::auth::{self, internal, CurrentUser},
    http::handlers::billing,
    http::handlers::{
        api_tokens::{self, Actor},
        teams::{self, InTeam},
        waitlist,
    },
    state::AppState,
};
use axum::extract::{Request, State};
use laravel::http::HeaderMap;
use laravel::prelude::*;
use laravel::routing::Router;
use sea_orm::ConnectionTrait;
use serde_json::{json, Value};

/// The routes written by hand as Laravel handlers below, as (method, path). The rest of the moved
/// routes are the controllers' own tables (`controllers::table`), registered by `routes`.
const HAND_MOVED: &[(&str, &str)] = &[
    ("GET", "/health"),
    ("GET", "/version"),
    ("GET", "/robots.txt"),
    ("GET", "/favicon.ico"),
    ("GET", "/icon.svg"),
    ("GET", "/openapi.json"),
    ("GET", "/v1/waitlist/count"),
    ("GET", "/auth/me"),
    ("GET", "/v1/me"),
    ("GET", "/v1/teams"),
    ("GET", "/v1/team"),
    ("GET", "/v1/team/members"),
    ("GET", "/v1/team/invitations"),
    ("GET", "/v1/team/billing"),
    ("GET", "/v1/team/credits"),
    ("GET", "/v1/api-tokens"),
];

/// Every route, as (method, path), in brain's router (`app::compose`). Any other method of one of these
/// paths is a `405`, and any other path a `404`.
pub fn all() -> Vec<(String, &'static str)> {
    let hand = HAND_MOVED.iter().map(|(m, p)| ((*m).to_owned(), *p));
    let tables = table::moved()
        .into_iter()
        .map(|r| (r.method.as_str().to_owned(), r.path));
    hand.chain(tables).chain(crate::routes::all()).collect()
}

/// A route from a controller's table: Laravel routes it, the controller's handler answers it.
fn register(route: &mut Router, moved: table::Route) {
    let methods = [moved.method.clone()];
    let path = moved.path;
    let moved = Arc::new(moved);
    route.on(
        &methods,
        path,
        move |state: Inject<AppState>, req: Request| {
            let moved = Arc::clone(&moved);
            async move { old(moved.call(AppState::clone(&state), req).await) }
        },
    );
}

pub fn routes(route: &mut Router) {
    for moved in table::moved() {
        register(route, moved);
    }
    crate::routes::register(route);
    route.get("/health", health);
    route.get("/version", version);
    route.get("/robots.txt", robots);
    route.get("/favicon.ico", favicon);
    route.get("/icon.svg", icon);
    route.get("/openapi.json", openapi);
    route.get("/v1/waitlist/count", waitlist_count);
    route.get("/auth/me", me);
    route.get("/v1/me", token_me);
    route.get("/v1/teams", teams_list);
    route.get("/v1/team", team_show);
    route.get("/v1/team/members", team_members);
    route.get("/v1/team/invitations", team_invitations);
    route.get("/v1/team/billing", team_billing);
    route.get("/v1/team/credits", team_credits);
    route.get("/v1/api-tokens", tokens_list);
}

// The team routes below call the old handlers as they are: same body, same answers. Their
// extractors run through `Old`, so the 401, 403 and 404 are brain's own, and `State(..)` is plain data.

/// The caller's team, and for an API token its set and name (session or token).
async fn token_me(state: Inject<AppState>, Old(actor): Old<Actor>) -> Response {
    old(api_tokens::me(State(AppState::clone(&state)), actor).await)
}

async fn teams_list(state: Inject<AppState>, Old(current): Old<CurrentUser>) -> Response {
    old(teams::list(State(AppState::clone(&state)), current).await)
}

async fn team_show(Old(team): Old<InTeam>) -> Response {
    old(teams::show(team).await)
}

async fn team_members(state: Inject<AppState>, Old(team): Old<InTeam>) -> Response {
    old(teams::members(State(AppState::clone(&state)), team).await)
}

async fn team_invitations(state: Inject<AppState>, Old(team): Old<InTeam>) -> Response {
    old(teams::invitations(State(AppState::clone(&state)), team).await)
}

async fn team_billing(state: Inject<AppState>, Old(team): Old<InTeam>) -> Response {
    old(billing::show(State(AppState::clone(&state)), team).await)
}

async fn team_credits(state: Inject<AppState>, Old(team): Old<InTeam>) -> Response {
    old(billing::credits(State(AppState::clone(&state)), team).await)
}

async fn tokens_list(state: Inject<AppState>, Old(team): Old<InTeam>) -> Response {
    old(api_tokens::list(State(AppState::clone(&state)), team).await)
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
