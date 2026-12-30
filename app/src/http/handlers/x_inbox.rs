//! The X inbox's settings and the actions on an X item (like, repost, hide a reply). Reading X
//! costs money, so `PUT /connections/{id}/x-inbox` is where a team turns it on for one account
//! and sets how often it is read and what it may spend a month (`x_inbox`). Owners and admins
//! change settings; every member can read them and act on items.
use crate::database::{ConnectionTrait, DbBackend, Statement, TransactionTrait};
use crate::http::extract::State;
use axum::{
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use uuid::Uuid;

use crate::http::handlers::auth::{internal, Body, FromWeb};
use crate::http::handlers::teams::InTeam;
use crate::http::handlers::waitlist::error;
use crate::http::handlers::x::{x_posts, x_replies};
use crate::http::requests::x_inbox::{ActionInput, XInboxInput};
use crate::http::resources::waitlist::Error;
use crate::http::resources::x_inbox::{Estimate, Limits, XInbox};
use crate::services::connectors::x::inbox::Granted;
use crate::services::numbered::{ItemId, ID_PARAM};
use crate::services::x_inbox::{self, Action, Choice, Settings};
use crate::{
    models::{db_err, InboxItem, SocialAccount},
    state::AppState,
};

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn usd(micros: i64) -> f64 {
    micros as f64 / 1e6
}

fn json(account: &SocialAccount, s: &Settings, billing: bool) -> XInbox {
    let g = Granted::of(account.meta["scope"].as_str());
    let e = x_inbox::estimate(s, Utc::now());
    XInbox {
        post: x_posts(&account.meta),
        reply: x_replies(&account.meta),
        enabled: s.enabled,
        read_dms: s.read_dms,
        poll_minutes: s.poll_minutes,
        budget_usd: usd(s.budget_micros),
        spent_usd: usd(s.spent_micros),
        paused: s.paused_reason.clone(),
        message: s
            .paused_reason
            .as_deref()
            .map(|r| x_inbox::pause_message(r, s.last_error.as_deref())),
        last_error: s.last_error.clone(),
        last_read_at: s.last_read_at,
        can_read_dms: g.dms,
        can_like: g.like,
        can_hide: g.hide,
        reconnect: account.meta["reconnect"].as_bool() == Some(true),
        credits: billing,
        reads_per_credit: x_inbox::READS_PER_CREDIT,
        estimate: Estimate {
            per_mention_usd: e.per_mention_usd,
            per_dm_usd: e.per_dm_usd,
            idle_month_usd: e.idle_month_usd,
            projected_month_usd: e.projected_month_usd,
        },
        limits: Limits {
            min_poll_minutes: x_inbox::MIN_POLL_MINUTES,
            max_poll_minutes: x_inbox::MAX_POLL_MINUTES,
            default_poll_minutes: x_inbox::DEFAULT_POLL_MINUTES,
            min_budget_usd: usd(x_inbox::MIN_BUDGET_MICROS),
            max_budget_usd: usd(x_inbox::MAX_BUDGET_MICROS),
            default_budget_usd: usd(x_inbox::DEFAULT_BUDGET_MICROS),
        },
    }
}

async fn account_of(team: Uuid, id: Uuid) -> Result<Option<SocialAccount>, crate::database::DbErr> {
    SocialAccount::of_team(team, id, "x", None)
        .await
        .map_err(crate::models::db_err)
}

/// The X inbox settings of an X account: off, 60 minutes and $2 a month until set. Any member.
#[utoipa::path(get, path = "/connections/{id}/x-inbox", tag = "inbox",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = XInbox), (status = 401, body = Error),
        (status = 404, body = Error)))]
pub async fn show(State(app): State<AppState>, t: InTeam, Path(id): Path<Uuid>) -> Response {
    let found = async {
        let Some(account) = account_of(t.team.id, id).await? else {
            return Ok(None);
        };
        let s = x_inbox::load(&app.db, id)
            .await?
            .unwrap_or_else(Settings::off);
        Ok::<_, crate::database::DbErr>(Some(json(&account, &s, app.billing.on())))
    };
    match found.await {
        Ok(Some(j)) => Json(j).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "x inbox read"),
    }
}

/// Sets the settings. Owners and admins. `409 reconnect_required` when turning it on for an
/// account X refused; `422` `invalid_poll` (15 to 1440 minutes), `invalid_budget` ($0.10 to
/// $100), or `reconnect_for_dms` (DMs asked for on an account connected without DM permission).
#[utoipa::path(put, path = "/connections/{id}/x-inbox", tag = "inbox", request_body = XInboxInput,
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = XInbox), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
pub async fn update(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
    Body(input): Body<XInboxInput>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let done = async {
        let Some(mut account) = account_of(t.team.id, id).await? else {
            return Ok(reply(StatusCode::NOT_FOUND, "not_found"));
        };
        let was = x_inbox::load(&app.db, id)
            .await?
            .unwrap_or_else(Settings::off);
        let budget = match input.budget_usd {
            Some(b) if !b.is_finite() => {
                return Ok(reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_budget"))
            }
            Some(b) => (b * 1e6).round() as i64,
            None => was.budget_micros,
        };
        let choice = Choice {
            enabled: input.enabled.unwrap_or(was.enabled),
            read_dms: input.read_dms.unwrap_or(was.read_dms),
            poll_minutes: input.poll_minutes.unwrap_or(was.poll_minutes),
            budget_micros: budget,
        };
        if let Err(code) = choice.checked() {
            return Ok(reply(StatusCode::UNPROCESSABLE_ENTITY, code));
        }
        let g = Granted::of(account.meta["scope"].as_str());
        if choice.read_dms && !g.dms {
            return Ok(reply(StatusCode::UNPROCESSABLE_ENTITY, "reconnect_for_dms"));
        }
        if choice.enabled && !was.enabled && account.meta["reconnect"].as_bool() == Some(true) {
            return Ok(reply(StatusCode::CONFLICT, "reconnect_required"));
        }
        // A change of the switches alone leaves the inbox without a row, so no budget applies.
        let reads = input.enabled.is_some()
            || input.read_dms.is_some()
            || input.poll_minutes.is_some()
            || input.budget_usd.is_some();
        if reads {
            x_inbox::save(&app.db, id, &choice).await?;
        }
        let mut switched = serde_json::Map::new();
        for (key, on) in [("x_post", input.post), ("x_reply", input.reply)] {
            if let Some(on) = on {
                switched.insert(key.into(), on.into());
                account.meta[key] = on.into();
            }
        }
        if !switched.is_empty() {
            app.db
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "UPDATE social_accounts SET meta = meta || $2 WHERE id = $1",
                    [id.into(), serde_json::Value::Object(switched).into()],
                ))
                .await?;
        }
        let s = x_inbox::load(&app.db, id)
            .await?
            .unwrap_or_else(Settings::off);
        Ok::<_, crate::database::DbErr>(Json(json(&account, &s, app.billing.on())).into_response())
    };
    done.await.unwrap_or_else(|e| internal(e, "x inbox save"))
}

/// Starts polling again after a pause (`credits`, `usage_capped`, `errors`): add credits or raise
/// the cap in the X developer console first. Owners and admins. It reads at the next minute and
/// never past the month's budget.
#[utoipa::path(post, path = "/connections/{id}/x-inbox/resume", tag = "inbox",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = XInbox), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error)))]
pub async fn resume(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let done = async {
        let Some(account) = account_of(t.team.id, id).await? else {
            return Ok(None);
        };
        x_inbox::resume(&app.db, id).await?;
        let s = x_inbox::load(&app.db, id)
            .await?
            .unwrap_or_else(Settings::off);
        Ok::<_, crate::database::DbErr>(Some(json(&account, &s, app.billing.on())))
    };
    match done.await {
        Ok(Some(j)) => Json(j).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "x inbox resume"),
    }
}

/// Likes, reposts, hides or shows again the post of an X comment or mention, once (X is not
/// asked twice). `204`. Every member; shares the reply rate limit; `409 action_in_progress` while another action on the item is going out. `422` with `error` and
/// `message` when X refuses (`x_reconnect_required` for an account connected without the
/// permission, `x_failed`, `rate_limited`, `not_repliable` for an item the action does not fit).
#[utoipa::path(post, path = "/inbox-items/{id}/x-action", tag = "inbox", request_body = ActionInput,
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 204), (status = 401, body = Error), (status = 404, body = Error),
        (status = 409, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn act(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    ItemId(id): ItemId,
    Body(input): Body<ActionInput>,
) -> Response {
    let Some(action) = Action::parse(&input.action) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_action");
    };
    let found = async {
        let item = InboxItem::query()
            .filter(InboxItem::id.eq(id))
            .filter(InboxItem::team_id.eq(t.team.id))
            .filter(InboxItem::platform.eq("x"))
            .first()
            .await
            .map_err(db_err)?;
        let Some(item) = item else { return Ok(None) };
        let account = SocialAccount::find(item.social_account_id)
            .await
            .map_err(crate::models::db_err)?;
        Ok::<_, crate::database::DbErr>(account.map(|a| (item, a)))
    };
    let (item, account) = match found.await {
        Ok(Some(found)) => found,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "x item read"),
    };
    if !app.limiters.post.hit(&app.db, t.current.0.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    // One action per item at a time, so a double click cannot take two credits: the lock lives in
    // this transaction, held across the call.
    let guard = async {
        let txn = app.db.begin().await?;
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 2)) AS ok",
            [item.id.to_string().into()],
        );
        let ok: bool = match txn.query_one_raw(stmt).await? {
            Some(r) => r.try_get("", "ok")?,
            None => false,
        };
        Ok::<_, crate::database::DbErr>(ok.then_some(txn))
    };
    let guard = match guard.await {
        Ok(Some(txn)) => txn,
        Ok(None) => return reply(StatusCode::CONFLICT, "action_in_progress"),
        Err(e) => return internal(e, "x action lock"),
    };
    let done = x_inbox::act(&app, &account, &item, action).await;
    let _ = guard.commit().await;
    match done {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            let status = match e {
                crate::services::connectors::bluesky::InboxError::RateLimited => {
                    StatusCode::TOO_MANY_REQUESTS
                }
                _ => StatusCode::UNPROCESSABLE_ENTITY,
            };
            let body = serde_json::json!({"error": e.code(), "message": e.message()});
            (status, Json(body)).into_response()
        }
    }
}

/// The documented routes of this area, merged into `/openapi.json` where the area sat before.
#[derive(utoipa::OpenApi)]
#[openapi(paths(show, update, resume, act))]
pub struct Doc;
