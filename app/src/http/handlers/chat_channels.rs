//! The current team's Slack, Discord and Telegram alert channels (see `crate::services::chat`): owners and admins
//! list, connect, change, test and remove them with a session. The channel's incoming webhook
//! URL is sealed and never answered: the API shows its host and last 4 characters.
use crate::database::{ConnectionTrait, DbBackend, QueryResult, Statement};
use axum::{
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use uuid::Uuid;

use crate::http::extract::State;
use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::error;
use crate::http::requests::chat_channels::{ChannelPatch, NewChannel};
use crate::http::resources::chat_channels::{ChannelTest, ChatChannel};
use crate::http::resources::waitlist::Error;
use crate::services::chat::{self, MAX_CHANNELS};
use crate::services::webhooks::MAX_URL_CHARS;
use crate::state::AppState;

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

const COLUMNS: &str =
    "id, kind, name, host, last4, to_jsonb(events) AS events, snippets, dead_at IS NOT NULL AS needs_reconnect, created_at";

fn channel_json(r: &QueryResult) -> Result<ChatChannel, crate::database::DbErr> {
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

/// The current team's alert channels, oldest first. Owners and admins.
#[utoipa::path(get, path = "/team/chat-channels", tag = "chat-channels",
    responses((status = 200, body = Vec<ChatChannel>), (status = 401, body = Error),
        (status = 403, body = Error)))]
pub async fn list(State(app): State<AppState>, t: InTeam) -> Response {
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

/// Connects a Slack, Discord or Telegram channel. The URL must be the platform's own incoming
/// webhook (`hooks.slack.com` or `discord.com`; on Telegram the `sendMessage` address of a bot of
/// yours with its `chat_id`), `https`, at a public address; a "SocialReins connected"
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
/// - `review_answered`: a client approved a review link's post, asked for changes or commented.
/// - `inbox_digest`: one message a day with the count of unanswered comments and mentions.
///
/// A message is a short title, a line or two and a link to the page in SocialReins. It never
/// holds a token, and carries a snippet of a message or a decision note only when `snippets`
/// is on.
#[utoipa::path(post, path = "/team/chat-channels", tag = "chat-channels", request_body = NewChannel,
    responses((status = 201, body = ChatChannel), (status = 401, body = Error),
        (status = 403, body = Error), (status = 409, body = Error), (status = 422, body = Error)))]
pub async fn create(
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
    let (name, events) = match body.validated() {
        Ok(v) => v,
        Err(invalid) => return invalid.into_response(),
    };
    let raw = body.url.trim();
    let Some(url) = app.webhooks.check_url(raw) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_url");
    };
    if !app.webhooks.allow_private && !chat::host_ok(&body.kind, &url) {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_url");
    }
    if !app.limiters.post.hit(&app.db, t.current.0.id).await {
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
            chat::body(&body.kind, &chat::test_payload(), &app.site.web_url).to_string(),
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
pub async fn change(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
    Body(body): Body<ChannelPatch>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let (name, events) = match body.validated() {
        Ok(v) => v,
        Err(invalid) => return invalid.into_response(),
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
pub async fn destroy(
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

/// Sends the "SocialReins connected" message again and answers what the platform said. An answer
/// that says the webhook is gone (`404` or `410`; on Telegram also `401` and `403`) marks the
/// channel `needs_reconnect`; a `2xx` clears it. Owners and admins; 10 a minute per user, shared
/// with publish now.
#[utoipa::path(post, path = "/team/chat-channels/{id}/test", tag = "chat-channels",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ChannelTest), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 429, body = Error)))]
pub async fn test(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    if !app.limiters.post.hit(&app.db, t.current.0.id).await {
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
    let body = chat::body(&kind, &chat::test_payload(), &app.site.web_url).to_string();
    let (status, error) = match app.webhooks.post_chat(&kind, &url, body).await {
        Ok(r) => (Some(r.status), None),
        Err(code) => (None, Some(code.to_owned())),
    };
    // What the platform says about the webhook decides whether the channel is alive.
    let dead = match status {
        Some(200..=299) => Some("NULL"),
        Some(s) if chat::is_gone(&kind, s) => Some("now()"),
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

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(list, create, change, destroy, test))]
pub struct Doc;
