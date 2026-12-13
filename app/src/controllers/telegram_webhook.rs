//! The Telegram webhook, `POST /webhooks/telegram/{account_id}` (decision 0045 in ArchBoss).
//! `PUT /connections/{id}/telegram-inbox` makes Telegram call it for a bot, with a random secret
//! in `X-Telegram-Bot-Api-Secret-Token`; brain keeps only the secret's hash on the account
//! (`meta.inbox.secret_hash`). The secret is checked before the body is read. A delivery that was
//! stored, or deliberately skipped (`telegram_inbox::parse`), is answered `200`; a database
//! failure is a `500`, so Telegram sends it again (storing is idempotent, and Telegram keeps an
//! unconfirmed update for 24 hours). The automations run after the `200`.
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use sea_orm::EntityTrait;
use serde_json::Value;
use uuid::Uuid;

use super::{auth::internal, waitlist::error};
use crate::{models::social_accounts, state::AppState, telegram_inbox};

/// Largest delivery taken: Telegram sends one update, and a message is at most 4096 characters.
pub(crate) const MAX_BODY_BYTES: usize = 128 * 1024;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

/// `404` for an account that is not a Telegram account with its inbox on, `401` when the secret
/// is not the one given to Telegram.
async fn receive(
    State(app): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let account = match social_accounts::Entity::find_by_id(id).one(&app.db).await {
        Ok(Some(a)) if a.provider == "telegram" => a,
        Ok(_) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "telegram webhook account"),
    };
    let inbox = &account.meta["inbox"];
    let Some(hash) = inbox["secret_hash"]
        .as_str()
        .filter(|_| inbox["enabled"].as_bool() == Some(true))
    else {
        return reply(StatusCode::NOT_FOUND, "not_found");
    };
    let sent = headers
        .get("x-telegram-bot-api-secret-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !socialreins_core::token::same(hash, &socialreins_core::token::hash(sent)) {
        return reply(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let Ok(update) = serde_json::from_slice::<Value>(&body) else {
        tracing::warn!("telegram webhook: body is not JSON");
        return StatusCode::OK.into_response();
    };
    let mut fresh = Vec::new();
    let stored = telegram_inbox::ingest(&app, &account, &update, &mut fresh).await;
    if !fresh.is_empty() {
        let later = app.clone();
        tokio::spawn(async move { telegram_inbox::follow_up(&later, fresh).await });
    }
    match stored {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => internal(e, "telegram webhook"),
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/webhooks/telegram/{account_id}", post(receive))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{plain, Route};
    vec![Route::post(
        "/webhooks/telegram/{account_id}",
        plain(MAX_BODY_BYTES),
        receive,
    )]
}
