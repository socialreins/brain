//! What a person does from a Bluesky inbox item beyond replying (`bluesky_actions`): like,
//! repost, follow, mute, block, hide a reply, delete our reply, report. Confirmed in the body and
//! logged. Members like, repost, follow and mute; owners and admins block, hide, delete a reply
//! and report.
use crate::bridge::{Old, OldBody};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, FromQueryResult, QueryFilter, Statement,
    TransactionTrait,
};
use serde_json::json;
use uuid::Uuid;

use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::{teams::InTeam, waitlist::error};
use crate::http::requests::inbox_actions::ActionInput;
use crate::http::resources::inbox_actions::{ActionDone, Actions, LogEntry};
use crate::services::bluesky_actions::{self as actions, Action, Extra};
use crate::services::connectors::bluesky::InboxError;
use crate::services::numbered::{ItemId, ID_PARAM};
use crate::{
    models::{inbox_items, social_accounts, InboxReply},
    state::AppState,
};

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

async fn find(
    app: &AppState,
    team: Uuid,
    id: Uuid,
) -> Result<Option<(inbox_items::Model, social_accounts::Model)>, sea_orm::DbErr> {
    let Some(item) = inbox_items::Entity::find_by_id(id)
        .filter(inbox_items::Column::TeamId.eq(team))
        .one(&app.db)
        .await?
    else {
        return Ok(None);
    };
    let account = social_accounts::Entity::find_by_id(item.social_account_id)
        .one(&app.db)
        .await?;
    Ok(account.map(|a| (item, a)))
}

fn failed(e: &InboxError) -> Response {
    let status = match e {
        InboxError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    let body = json!({ "error": e.code(), "message": e.message() });
    (status, Json(body)).into_response()
}

/// The account's live state toward an item's post and author, and what was done to it from here,
/// newest first. Every member.
#[utoipa::path(get, path = "/inbox-items/{id}/actions", tag = "inbox",
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Actions), (status = 401, body = crate::http::resources::waitlist::Error),
        (status = 404, body = crate::http::resources::waitlist::Error)))]
pub async fn list(
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(ItemId(id)): Old<ItemId>,
) -> Response {
    if !app.live_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let (item, account) = match find(&app, t.team.id, id).await {
        Ok(Some(found)) => found,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "inbox item read"),
    };
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT id, action, status, target, error, (detail->>'reply_id')::uuid AS reply_id, \
         done_by, created_at FROM inbox_actions \
         WHERE inbox_item_id = $1 ORDER BY created_at DESC, id DESC LIMIT 100",
        [id.into()],
    );
    let rows = match app.db.query_all_raw(stmt).await {
        Ok(rows) => rows,
        Err(e) => return internal(e, "inbox actions read"),
    };
    let log: Result<Vec<LogEntry>, _> = rows
        .iter()
        .map(|r| LogEntry::from_query_result(r, ""))
        .collect();
    let Ok(log) = log else {
        return internal("unreadable row", "inbox actions read");
    };
    let hidden = log
        .iter()
        .find(|l| l.status == "done" && matches!(l.action.as_str(), "hide_reply" | "unhide_reply"))
        .is_some_and(|l| l.action == "hide_reply");
    let (viewer, viewer_error) = if item.platform == "bluesky" {
        match actions::viewer(&app, &account, &item).await {
            Ok(v) => (Some(v), None),
            Err(e) => (None, Some(e.code())),
        }
    } else {
        (None, Some("unsupported_platform"))
    };
    let convo = if item.kind == "dm" && item.platform == "bluesky" {
        actions::convo(&app, &account, &item).await.ok().flatten()
    } else {
        None
    };
    Json(Actions {
        viewer,
        viewer_error,
        convo,
        hidden,
        log,
    })
    .into_response()
}

/// Does one action from an item, confirmed (`confirm: true`, else `422 confirm_required`) and
/// logged. `403` when a member asks for what only owners and admins do; `422` with `error` and
/// `message` when it cannot be done (`not_applicable`, `not_our_thread`, `own_account`,
/// `invalid_reason`, `too_many_hidden`, and the Bluesky errors of a reply) or `429`. At most 60 a
/// minute per user, shared with thread reads.
#[utoipa::path(post, path = "/inbox-items/{id}/actions", tag = "inbox", request_body = ActionInput,
    params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = ActionDone), (status = 401, body = crate::http::resources::waitlist::Error),
        (status = 403, body = crate::http::resources::waitlist::Error), (status = 404, body = crate::http::resources::waitlist::Error),
        (status = 422, body = crate::http::resources::waitlist::Error), (status = 429, body = crate::http::resources::waitlist::Error)))]
pub async fn act(
    Old(_): Old<FromWeb>,
    Old(State(app)): Old<State<AppState>>,
    Old(t): Old<InTeam>,
    Old(ItemId(id)): Old<ItemId>,
    OldBody(Body(input)): OldBody<Body<ActionInput>>,
) -> Response {
    if input.action.manages() && !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    if !input.confirm {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "confirm_required");
    }
    if input
        .reason
        .as_ref()
        .is_some_and(|r| r.chars().count() > 2000)
    {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_reason");
    }
    let (item, account) = match find(&app, t.team.id, id).await {
        Ok(Some(found)) => found,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "inbox item read"),
    };
    let reply_row = match input.reply_id {
        Some(rid) => match InboxReply::query()
            .filter(InboxReply::id.eq(rid) & InboxReply::inbox_item_id.eq(item.id))
            .first()
            .await
        {
            Ok(Some(r)) => Some(r),
            Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
            Err(e) => return internal(crate::models::db_err(e), "inbox reply read"),
        },
        None => None,
    };
    if !app.live_limiter.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    // One attempt at a time per item and action, so a double click cannot like twice or file a
    // report twice: the lock lives in this transaction, held across the call and its log.
    let guard = async {
        let txn = app.db.begin().await?;
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 2)) AS ok",
            [format!("{}:{}", item.id, input.action.as_str()).into()],
        );
        let ok: bool = match txn.query_one_raw(stmt).await? {
            Some(r) => r.try_get("", "ok")?,
            None => false,
        };
        Ok::<_, sea_orm::DbErr>(ok.then_some(txn))
    };
    let guard = match guard.await {
        Ok(Some(txn)) => txn,
        Ok(None) => return reply(StatusCode::CONFLICT, "action_in_progress"),
        Err(e) => return internal(e, "inbox action lock"),
    };
    // A report is made once per target: a second click must not file it again.
    if input.action == Action::Report {
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT 1 FROM inbox_actions WHERE inbox_item_id = $1 AND action = 'report' \
             AND status = 'done' AND detail->>'account' = $2",
            [item.id.into(), input.account.to_string().into()],
        );
        match app.db.query_one_raw(stmt).await {
            Ok(Some(_)) => return reply(StatusCode::CONFLICT, "already_reported"),
            Ok(None) => {}
            Err(e) => return internal(e, "inbox actions read"),
        }
    }
    let extra = Extra {
        reply: reply_row.as_ref(),
        reason_type: input.reason_type.as_deref(),
        reason: input.reason.as_deref(),
        account: input.account,
        emoji: input.emoji.as_deref(),
    };
    let outcome = actions::perform(&app, &account, &item, input.action, &extra).await;
    if outcome == Err(InboxError::Reconnect) {
        crate::jobs::expiry::flag_reconnect(&app.db, account.id).await;
    }
    // What was said to the moderators stays out of the log: only its length and kind.
    let detail = json!({
        "account": input.account,
        "reply_id": input.reply_id,
        "emoji": input.emoji,
        "reason_type": input.reason_type,
        "reason_chars": input.reason.as_ref().map(|r| r.chars().count()),
    });
    if let Err(e) = actions::log(
        &app,
        &item,
        Some(t.current.0.id),
        input.action,
        &outcome,
        detail,
    )
    .await
    {
        // The action happened (or not); the log is what failed.
        tracing::error!(error = %e, item = %item.id, "inbox action not logged");
    }
    let _ = guard.commit().await;
    match outcome {
        Ok(remote_id) => Json(ActionDone {
            action: input.action,
            remote_id,
        })
        .into_response(),
        Err(e) => failed(&e),
    }
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(list, act))]
pub struct Doc;
