//! The Meta webhook, `/webhooks/meta`, registered in the Meta app (callback URL
//! `{BRAIN_URL}/webhooks/meta`, verify token `META_WEBHOOK_VERIFY_TOKEN`). `GET` answers the
//! subscribe handshake. `POST` takes the deliveries for Pages (`object=page`: feed comments and
//! Messenger messages) and Instagram (`comments`, `messages`): the signature of the raw body is
//! checked before anything is read, then the items are stored (`meta_inbox`) and the rest of
//! the work (names, links, automations) runs after the `200`.
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    body::{Bytes, HttpBody},
    extract::{FromRequest, Query, Request},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::Value;
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::http::extract::State;
use crate::http::handlers::auth::internal;
use crate::http::handlers::waitlist::error;
use crate::http::reply::Reply;
use crate::services::{
    meta_inbox,
    places::{self, Places},
};
use crate::state::AppState;

/// Largest delivery taken. Meta puts up to 1,000 updates in one and escapes what is not ASCII (an
/// emoji is 12 bytes): 1,000 comments of 300 emoji each are 4.15 MB. A refused delivery is lost for
/// good after 36 hours, and Meta stops sending to a webhook that keeps refusing.
pub(crate) const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// A delivery up to this size is read at once. A larger one needs a place in `LARGE` first: anybody
/// can post here, and the signature can only be checked with the whole body in memory. It keeps the
/// place while it is stored, so a few of them leave the database free for the rest.
const SMALL_BODY_BYTES: u64 = 256 * 1024;
static LARGE: Semaphore = Semaphore::const_new(4);
/// How long a large one may wait for its place and arrive, so a slow sender cannot keep a place.
const LARGE_WAIT: Duration = Duration::from_secs(10);

/// When a refusal was last logged as an error: once an hour is enough to be seen, and anybody can
/// cause one.
static REFUSED: Mutex<Option<Instant>> = Mutex::new(None);
const REFUSED_EVERY: Duration = Duration::from_secs(3600);

/// Refuses a delivery that was not read, and says so: Meta only shows it as a failed delivery.
fn refused(status: StatusCode, code: &str, bytes: Option<u64>) -> Reply {
    let mut last = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|at| at.elapsed() >= REFUSED_EVERY) {
        *last = Some(Instant::now());
        tracing::error!(?bytes, code, "meta webhook: a delivery was refused unread");
    } else {
        tracing::warn!(?bytes, code, "meta webhook: a delivery was refused unread");
    }
    error(status, code)
}

/// The raw body, and the place a large one holds until it is dealt with.
async fn read(request: Request) -> Result<(Bytes, Option<SemaphorePermit<'static>>), Reply> {
    let bytes = request.body().size_hint().exact();
    let small = bytes.is_some_and(|n| n <= SMALL_BODY_BYTES);
    let reading = async {
        let place = match small {
            true => None,
            false => LARGE.acquire().await.ok(),
        };
        (Bytes::from_request(request, &()).await, place)
    };
    let (body, place) = if small {
        reading.await
    } else {
        match tokio::time::timeout(LARGE_WAIT, reading).await {
            Ok(read) => read,
            Err(_) => return Err(refused(StatusCode::TOO_MANY_REQUESTS, "busy", bytes)),
        }
    };
    match body {
        Ok(body) => Ok((body, place)),
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            Err(refused(e.status(), "payload_too_large", bytes))
        }
        Err(e) => Err(error(e.status(), "invalid_body")),
    }
}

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
/// sends it again (storing is idempotent). One over `MAX_BODY_BYTES` is a `413`, and a large one
/// that finds no place in time a `429`.
pub async fn receive(
    State(app): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    if !app.connectors.meta.configured() {
        return reply(StatusCode::NOT_FOUND, "not_found");
    }
    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if signature.is_empty() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let (body, _place) = match read(request).await {
        Ok(read) => read,
        Err(refusal) => return refusal.into_response(),
    };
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
