//! `POST /webhooks/self-check`: the address the admin's "Check my setup" page has the server call
//! through its own public `BRAIN_URL`, to learn that a request from outside reaches this brain and
//! not a proxy's error page or another service. It answers only a value sealed with
//! `ENCRYPTION_KEY` in the last two minutes (`diagnostics::open_self_check`), by giving back the
//! random value inside, and does nothing else: it reads no data and writes none. Anyone else
//! gets `403 forbidden`.
use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;

use crate::http::extract::State;
use crate::http::handlers::waitlist::error;
use crate::services::diagnostics::{open_self_check, SELF_CHECK_HEADER};
use crate::state::AppState;

pub async fn receive(State(app): State<AppState>, headers: HeaderMap) -> Response {
    let echo = headers
        .get(SELF_CHECK_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| open_self_check(&app.cipher, v, Utc::now().timestamp()));
    match echo {
        Some(echo) => Json(serde_json::json!({"ok": true, "echo": echo})).into_response(),
        None => error(StatusCode::FORBIDDEN, "forbidden").into_response(),
    }
}
