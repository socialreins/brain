//! The Meta webhook, `/webhooks/meta`, registered in the Meta app (callback URL
//! `{BRAIN_URL}/webhooks/meta`, verify token `META_WEBHOOK_VERIFY_TOKEN`). `GET` answers the
//! subscribe handshake. `POST` takes the deliveries for Pages (`object=page`: feed comments and
//! Messenger messages) and Instagram (`comments`, `messages`): the signature of the raw body is
//! checked before anything is read, then the items are stored (`meta_inbox`) and the rest of
//! the work (names, links, automations) runs after the `200`.
use std::collections::HashMap;

use axum::{
    body::Bytes,
    extract::Query,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::Value;

use crate::http::extract::State;
use crate::http::handlers::auth::internal;
use crate::http::handlers::waitlist::error;
use crate::services::{
    meta_inbox,
    places::{self, Places},
};
use crate::state::AppState;

/// Largest delivery taken. Meta batches events; a few hundred fit in this.
pub(crate) const MAX_BODY_BYTES: usize = 256 * 1024;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

/// `GET /webhooks/meta`: the handshake. `hub.mode=subscribe` and a `hub.verify_token` equal to
/// `META_WEBHOOK_VERIFY_TOKEN` (or the one saved in the admin console) get `hub.challenge` back as plain text; `403` otherwise, `404`
/// while neither is set.
pub async fn verify(
    State(app): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(token) = app.connectors.meta.verify_token() else {
        return reply(StatusCode::NOT_FOUND, "not_found");
    };
    let sent = q.get("hub.verify_token").map_or("", String::as_str);
    let ok = q.get("hub.mode").map(String::as_str) == Some("subscribe")
        && socialreins_core::token::same(&token, sent);
    match (ok, q.get("hub.challenge")) {
        (true, Some(challenge)) => (
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            challenge.clone(),
        )
            .into_response(),
        _ => reply(StatusCode::FORBIDDEN, "forbidden"),
    }
}

/// Where the items of deliveries are followed up (names, links, automations): a few at once across
/// the process, and never all of them for one account.
static FOLLOW_UPS: std::sync::LazyLock<Places> = std::sync::LazyLock::new(Places::default);

/// `POST /webhooks/meta`: `403` unless `X-Hub-Signature-256` is the HMAC-SHA256 of the raw body
/// under `META_APP_SECRET` (`404` while Meta is not set up). A signed delivery is answered
/// `200` once its items are stored, whatever it holds; a database failure is a `500`, so Meta
/// sends it again (storing is idempotent).
pub async fn receive(State(app): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !app.connectors.meta.configured() {
        return reply(StatusCode::NOT_FOUND, "not_found");
    }
    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !app.connectors.meta.signed(&body, signature) {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
        tracing::warn!("meta webhook: signed body is not JSON");
        return StatusCode::OK.into_response();
    };
    let mut fresh = Vec::new();
    let stored = meta_inbox::ingest(&app, &payload, &mut fresh).await;
    // Even after an error: a redelivery finds these items stored and would not run them again.
    // Each account's items on their own, in their order: one account's hanging network must not
    // hold another's that came in the same delivery.
    while let Some(account) = fresh.first().map(|i| i.0.id) {
        let (mine, rest): (meta_inbox::Stored, _) =
            fresh.into_iter().partition(|i| i.0.id == account);
        fresh = rest;
        let later = app.clone();
        crate::http::task::spawn(async move {
            // Waits its turn: a burst of deliveries (a viral post) must not run every automation
            // at once. What is still waiting is stored, and the sweep takes it after 2 minutes.
            let well = || places::well(later.db.clone());
            FOLLOW_UPS
                .run(account, well, || follow_up(&later, mine))
                .await;
        });
    }
    match stored {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => internal(e, "meta webhook"),
    }
}

/// Follows up one account's items that nobody took while they waited; how many those were.
async fn follow_up(app: &AppState, fresh: meta_inbox::Stored) -> usize {
    // The sweep may have taken some meanwhile: they are not run a second time.
    let ids: Vec<uuid::Uuid> = fresh.iter().map(|i| i.1.id).collect();
    let waiting = crate::database::Statement::from_sql_and_values(
        crate::database::DbBackend::Postgres,
        "SELECT id FROM inbox_items WHERE id = ANY($1) AND automated_at IS NULL",
        [ids.into()],
    );
    let still: std::collections::HashSet<uuid::Uuid> =
        match crate::database::ConnectionTrait::query_all_raw(&app.db, waiting).await {
            Ok(rows) => rows
                .iter()
                .filter_map(|r| r.try_get("", "id").ok())
                .collect(),
            // Cannot tell: run them all, as before (a run is claimed once per item).
            Err(_) => fresh.iter().map(|i| i.1.id).collect(),
        };
    let fresh: Vec<_> = fresh
        .into_iter()
        .filter(|i| still.contains(&i.1.id))
        .collect();
    let items = fresh.len();
    if items > 0 {
        meta_inbox::follow_up(app, fresh).await;
    }
    items
}
