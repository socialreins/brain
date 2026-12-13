//! The current team's Slack and Discord alert channels (see `crate::chat`): owners and admins
//! list, connect, change, test and remove them with a session. The channel's incoming webhook
//! URL is sealed and never answered: the API shows its host and last 4 characters.
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset};
use sea_orm::{ConnectionTrait, DbBackend, QueryResult, Statement};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    auth::{internal, Body, FromWeb},
    teams::InTeam,
    waitlist::{error, Error},
};
use crate::{
    chat::{self, EVENTS, MAX_CHANNELS},
    state::AppState,
    webhooks::MAX_URL_CHARS,
};

#[derive(Serialize, ToSchema)]
pub struct ChatChannel {
    pub id: Uuid,
    /// `slack` or `discord`.
    pub kind: String,
    pub name: String,
    /// The webhook URL's host, e.g. `hooks.slack.com`. The URL itself is never answered.
    pub host: String,
    /// The last 4 characters of the URL.
    pub last4: String,
    /// What it posts: `post_failed`, `post_published`, `account_reconnect`,
    /// `approval_requested`, `approval_decided`, `inbox_digest`.
    pub events: Vec<String>,
    /// Whether a comment digest and an approval note carry a short snippet.
    pub snippets: bool,
    /// The platform said the webhook no longer exists (`404` or `410`): nothing is sent until a
    /// test message works again, or the channel is removed and added anew.
    pub needs_reconnect: bool,
    pub created_at: DateTime<FixedOffset>,
}

#[derive(Deserialize, ToSchema)]
pub struct NewChannel {
    /// `slack` (a `https://hooks.slack.com/services/...` URL) or `discord` (a
    /// `https://discord.com/api/webhooks/...` URL).
    pub kind: String,
    /// A label for the list, 1 to 60 characters.
    pub name: String,
    /// The channel's incoming webhook URL, at most 2000 characters.
    pub url: String,
    pub events: Vec<String>,
    #[serde(default)]
    pub snippets: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct ChannelPatch {
    pub name: Option<String>,
    pub events: Option<Vec<String>>,
    pub snippets: Option<bool>,
}

#[derive(Serialize, ToSchema)]
pub struct ChannelTest {
    /// The platform's HTTP status; `null` when it was not reached.
    pub status: Option<u16>,
    /// `blocked_address`, `timeout` or `unreachable` when it was not reached.
    pub error: Option<String>,
}

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

const COLUMNS: &str =
    "id, kind, name, host, last4, events, snippets, dead_at IS NOT NULL AS needs_reconnect, created_at";

fn channel_json(r: &QueryResult) -> Result<ChatChannel, sea_orm::DbErr> {
    Ok(ChatChannel {
        id: r.try_get("", "id")?,
        kind: r.try_get("", "kind")?,
        name: r.try_get("", "name")?,
        host: r.try_get("", "host")?,
        last4: r.try_get("", "last4")?,
        events: r.try_get("", "events")?,
        snippets: r.try_get("", "snippets")?,
        needs_reconnect: r.try_get("", "needs_reconnect")?,
        created_at: r.try_get("", "created_at")?,
    })
}

/// The picked events, each known, once, in the API's order; `None` when one is not known.
fn events_of(picked: &[String]) -> Option<Vec<String>> {
    if picked.iter().any(|e| !EVENTS.contains(&e.as_str())) {
        return None;
    }
    Some(
        EVENTS
            .iter()
            .filter(|e| picked.iter().any(|p| p == *e))
            .map(|e| (*e).to_owned())
            .collect(),
    )
}

/// A label: 1 to 60 characters, one line.
fn name_of(raw: &str) -> Option<String> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (1..=60).contains(&name.chars().count()).then_some(name)
}

/// The current team's alert channels, oldest first. Owners and admins.
#[utoipa::path(get, path = "/team/chat-channels", tag = "chat-channels",
    responses((status = 200, body = Vec<ChatChannel>), (status = 401, body = Error),
        (status = 403, body = Error)))]
async fn list(State(app): State<AppState>, t: InTeam) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let rows = app
        .db
        .query_all_raw(stmt(
            &format!(
                "SELECT {COLUMNS} FROM chat_channels WHERE team_id = $1 ORDER BY created_at, id"
            ),
            vec![t.team.id.into()],
        ))
        .await;
    match rows.and_then(|rows| rows.iter().map(channel_json).collect::<Result<Vec<_>, _>>()) {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "chat channels read"),
    }
}

/// Connects a Slack or Discord channel. The URL must be the platform's own incoming webhook
/// (`hooks.slack.com` or `discord.com`), `https`, at a public address; a "SocialReins connected"
/// message is sent first and the channel is saved only when the platform takes it (else `422
/// channel_unreachable`). At most 5 a team (`409 limit`). Owners and admins, with a sign-in from
/// the last 10 minutes (else `403 reauth_required`).
///
/// Events a channel can post, each queued once per channel and sent in the background with the
/// same retries as webhooks (1 and 5 minutes, 30 minutes, 2, 6, 12 and 24 hours):
///
/// - `post_failed`, `post_published`: one message per target.
/// - `account_reconnect`: a connection that ended or is refused, or ends within 7 days.
/// - `approval_requested`, `approval_decided`.
/// - `inbox_digest`: one message a day with the count of unanswered comments and mentions.
///
/// A message is a short title, a line or two and a link to the page in SocialReins. It never
/// holds a token, and carries a snippet of a message or a decision note only when `snippets`
/// is on.
#[utoipa::path(post, path = "/team/chat-channels", tag = "chat-channels", request_body = NewChannel,
    responses((status = 201, body = ChatChannel), (status = 401, body = Error),
        (status = 403, body = Error), (status = 409, body = Error), (status = 422, body = Error)))]
async fn create(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(body): Body<NewChannel>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    if !t.current.recent() {
        return reply(StatusCode::FORBIDDEN, "reauth_required");
    }
    if !chat::valid_kind(&body.kind) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_kind");
    }
    let (Some(name), Some(events)) = (name_of(&body.name), events_of(&body.events)) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_body");
    };
    let raw = body.url.trim();
    let Some(url) = app.webhooks.check_url(raw) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_url");
    };
    if !app.webhooks.allow_private && !chat::host_ok(&body.kind, &url) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_url");
    }
    if !app.post_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let count = app
        .db
        .query_one_raw(stmt(
            "SELECT count(*)::bigint AS n FROM chat_channels WHERE team_id = $1",
            vec![t.team.id.into()],
        ))
        .await
        .map(|r| r.and_then(|r| r.try_get::<i64>("", "n").ok()).unwrap_or(0));
    match count {
        Ok(n) if n >= MAX_CHANNELS => return reply(StatusCode::CONFLICT, "limit"),
        Ok(_) => {}
        Err(e) => return internal(e, "chat channel count"),
    }
    // The test message comes first: a URL the platform refuses is never saved.
    let sent = app
        .webhooks
        .post_chat(
            &body.kind,
            url.as_str(),
            chat::body(&body.kind, &chat::test_payload(), &app.web_url).to_string(),
        )
        .await;
    if !matches!(sent, Ok(r) if (200..300).contains(&r.status)) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "channel_unreachable");
    }
    let id = Uuid::now_v7();
    let saved = app
        .db
        .query_one_raw(stmt(
            &format!(
                "INSERT INTO chat_channels (id, team_id, kind, name, url, host, last4, events, \
                 snippets, created_by) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
                 RETURNING {COLUMNS}"
            ),
            vec![
                id.into(),
                t.team.id.into(),
                body.kind.into(),
                name.into(),
                app.cipher.encrypt(url.as_str().as_bytes()).into(),
                url.host_str().unwrap_or_default().to_owned().into(),
                chat::last4(&url).into(),
                events.into(),
                body.snippets.into(),
                t.current.0.id.into(),
            ],
        ))
        .await;
    match saved.map(|r| r.as_ref().map(channel_json).transpose()) {
        Ok(Ok(Some(c))) => (StatusCode::CREATED, Json(c)).into_response(),
        Ok(Ok(None)) => internal("no row", "chat channel insert"),
        Ok(Err(e)) | Err(e) => internal(e, "chat channel insert"),
    }
}

/// Changes a channel's name, events or snippets. Owners and admins.
#[utoipa::path(patch, path = "/team/chat-channels/{id}", tag = "chat-channels",
    params(("id" = Uuid, Path)), request_body = ChannelPatch,
    responses((status = 200, body = ChatChannel), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn change(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
    Body(body): Body<ChannelPatch>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let name = match body.name.as_deref().map(name_of) {
        Some(None) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_body"),
        Some(some) => some,
        None => None,
    };
    let events = match body.events.as_deref().map(events_of) {
        Some(None) => return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_body"),
        Some(some) => some,
        None => None,
    };
    let saved = app
        .db
        .query_one_raw(stmt(
            &format!(
                "UPDATE chat_channels SET name = COALESCE($3, name), \
                 events = COALESCE($4, events), snippets = COALESCE($5, snippets), \
                 updated_at = now() WHERE id = $1 AND team_id = $2 RETURNING {COLUMNS}"
            ),
            vec![
                id.into(),
                t.team.id.into(),
                name.into(),
                events.into(),
                body.snippets.into(),
            ],
        ))
        .await;
    match saved.map(|r| r.as_ref().map(channel_json).transpose()) {
        Ok(Ok(Some(c))) => Json(c).into_response(),
        Ok(Ok(None)) => reply(StatusCode::NOT_FOUND, "not_found"),
        Ok(Err(e)) | Err(e) => internal(e, "chat channel update"),
    }
}

/// Removes a channel and its pending messages, `204`. Owners and admins.
#[utoipa::path(delete, path = "/team/chat-channels/{id}", tag = "chat-channels",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
async fn destroy(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let done = app
        .db
        .execute_raw(stmt(
            "DELETE FROM chat_channels WHERE id = $1 AND team_id = $2",
            vec![id.into(), t.team.id.into()],
        ))
        .await;
    match done {
        Ok(r) if r.rows_affected() == 1 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "chat channel delete"),
    }
}

/// Sends the "SocialReins connected" message again and answers what the platform said. A `404` or `410` marks the channel `needs_reconnect`; a `2xx` clears it. Owners
/// and admins; 10 a minute per user, shared with publish now.
#[utoipa::path(post, path = "/team/chat-channels/{id}/test", tag = "chat-channels",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ChannelTest), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 429, body = Error)))]
async fn test(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    if !app.post_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let found = app
        .db
        .query_one_raw(stmt(
            "SELECT kind, url FROM chat_channels WHERE id = $1 AND team_id = $2",
            vec![id.into(), t.team.id.into()],
        ))
        .await;
    let row = match found {
        Ok(Some(r)) => r,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "chat channel read"),
    };
    let (kind, sealed) = match (
        row.try_get::<String>("", "kind"),
        row.try_get::<Vec<u8>>("", "url"),
    ) {
        (Ok(k), Ok(u)) => (k, u),
        (Err(e), _) | (_, Err(e)) => return internal(e, "chat channel read"),
    };
    let Some(url) = app
        .cipher
        .decrypt(&sealed)
        .and_then(|b| String::from_utf8(b).ok())
        .filter(|u| u.chars().count() <= MAX_URL_CHARS)
    else {
        return internal("url not readable", "chat channel url");
    };
    let body = chat::body(&kind, &chat::test_payload(), &app.web_url).to_string();
    let (status, error) = match app.webhooks.post_chat(&kind, &url, body).await {
        Ok(r) => (Some(r.status), None),
        Err(code) => (None, Some(code.to_owned())),
    };
    // What the platform says about the webhook decides whether the channel is alive.
    let dead = match status {
        Some(200..=299) => Some("NULL"),
        Some(404 | 410) => Some("now()"),
        _ => None,
    };
    if let Some(dead) = dead {
        let set = app
            .db
            .execute_raw(stmt(
                &format!("UPDATE chat_channels SET dead_at = {dead} WHERE id = $1"),
                vec![id.into()],
            ))
            .await;
        if let Err(e) = set {
            return internal(e, "chat channel state");
        }
    }
    Json(ChannelTest { status, error }).into_response()
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list, create))
        .routes(routes!(change, destroy))
        .routes(routes!(test))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{Route, V1};
    vec![
        Route::get("/v1/team/chat-channels", V1, list),
        Route::post("/v1/team/chat-channels", V1, create),
        Route::patch("/v1/team/chat-channels/{id}", V1, change),
        Route::delete("/v1/team/chat-channels/{id}", V1, destroy),
        Route::post("/v1/team/chat-channels/{id}/test", V1, test),
    ]
}
