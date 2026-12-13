//! Connect a Telegram channel or group with the team's own bot (decision 0036 in ArchBoss):
//! `POST /connections/telegram` takes the bot's token and the chat, checks both with the Bot API
//! (`connectors::telegram::Telegram::connect`) and saves the chat as a `telegram` account in the
//! team's default set. There is no OAuth: holding the token of a bot that may post in the chat
//! is the proof of control. The token is sealed like every other credential, is in no answer
//! and no log line, and never expires, so nothing renews it. One bot can serve several chats:
//! each chat is its own account, and connecting a chat again replaces its token.
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use sea_orm::{ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    auth::{internal, Body, FromWeb},
    connections::{save_account, Connection},
    teams::InTeam,
    waitlist::{error, Error},
};
use crate::{
    connectors::telegram::{self, Error as TelegramError},
    models::social_accounts,
    rate_limit::{daily_refund, daily_reserve, ClientIp},
    state::AppState,
    telegram_inbox::{self, SwitchError},
};

/// Daily cap on one user's Telegram connect attempts (`rate_limit::daily_reserve`), refused
/// ones included: each tries a token on Telegram.
const PER_USER: i64 = 30;

/// No `Debug`: it holds the token.
#[derive(Deserialize, ToSchema)]
pub struct TelegramLogin {
    /// The bot's token from @BotFather, e.g. `123456:ABC-DEF...`. Stored encrypted, never
    /// returned.
    pub bot_token: String,
    /// The channel or group: its `@username` (a `t.me/username` link is fine) or its numeric
    /// chat id, e.g. `-1001234567890`, which a private chat needs.
    pub chat: String,
}

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn telegram_error(e: TelegramError) -> Response {
    let status = match e {
        // Not 401: the web app reads that as a lost session.
        TelegramError::InvalidToken
        | TelegramError::InvalidChat
        | TelegramError::ChatNotFound
        | TelegramError::ChatNotSupported
        | TelegramError::CannotPost => StatusCode::UNPROCESSABLE_ENTITY,
        TelegramError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        TelegramError::Unreachable | TelegramError::Failed => StatusCode::BAD_GATEWAY,
    };
    reply(status, e.code())
}

/// Connects a Telegram channel or group through the team's own bot, or replaces the stored bot
/// token when the team already has the chat (`200` instead of `201`). Owners and admins.
/// Telegram is asked whether the token is a bot's (`invalid_token`), whether the bot can see
/// the chat (`chat_not_found`; `chat_not_supported` for a private chat with a person) and
/// whether it may post there (`bot_cannot_post`: in a channel the bot must be an administrator
/// with the right to post messages; in a group an administrator, or a member the group lets
/// send messages, photos and videos). Nothing is sent to the chat. The account's `external_id`
/// is the chat id, `handle` its `@username` when it has one (only then do posts get a link),
/// `display_name` its title; there is no picture. Throttled like the Bluesky connect: per IP,
/// 5 a minute and 30 a day per user. `telegram_unreachable` and `telegram_failed` are `502`.
#[utoipa::path(post, path = "/connections/telegram", tag = "connections", request_body = TelegramLogin,
    responses((status = 201, body = Connection), (status = 200, body = Connection),
        (status = 401, body = Error), (status = 402, body = Error), (status = 403, body = Error),
        (status = 422, body = Error), (status = 429, body = Error), (status = 502, body = Error)))]
async fn connect_telegram(
    _: FromWeb,
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    t: InTeam,
    Body(body): Body<TelegramLogin>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let user_id = t.current.0.id;
    if !app.login_limiter.allow(&app.db, ip).await
        || !app.connect_limiter.hit(&app.db, user_id).await
    {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    // Both are checked for shape before anything leaves brain: the token goes into the path
    // of every Bot API call.
    let Some(token) = telegram::token(&body.bot_token) else {
        return telegram_error(TelegramError::InvalidToken);
    };
    let Some(chat) = telegram::chat(&body.chat) else {
        return telegram_error(TelegramError::InvalidChat);
    };
    let cap = [(format!("telegram:user:{user_id}"), PER_USER)];
    let reserved = match daily_reserve(&app.db, &cap).await {
        Ok(Some(ids)) => ids,
        Ok(None) => return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        Err(e) => return internal(e, "telegram cap"),
    };
    let found = match app.telegram.connect(token, &chat).await {
        Ok(found) => found,
        Err(e) => {
            // An outage is not the caller's attempt.
            if matches!(e, TelegramError::Unreachable | TelegramError::Failed) {
                daily_refund(&app.db, &reserved).await;
            }
            return telegram_error(e);
        }
    };
    // A reconnect keeps the inbox switch: Telegram still calls the same address with the same
    // secret, and `meta` is replaced whole below.
    let inbox = match social_accounts::Entity::find()
        .filter(social_accounts::Column::TeamId.eq(t.team.id))
        .filter(social_accounts::Column::Provider.eq("telegram"))
        .filter(social_accounts::Column::ExternalId.eq(found.chat_id.to_string()))
        .one(&app.db)
        .await
    {
        // Only for the same bot: another one was never pointed at this address.
        Ok(old) => old
            .filter(|a| a.meta["bot_id"].as_i64() == Some(found.bot_id))
            .map(|a| a.meta["inbox"].clone())
            .filter(|i| i.is_object()),
        Err(e) => return internal(e, "telegram account read"),
    };
    let now = Utc::now().fixed_offset();
    let new_id = Uuid::now_v7();
    let row = social_accounts::ActiveModel {
        id: Set(new_id),
        team_id: Set(t.team.id),
        provider: Set("telegram".into()),
        external_id: Set(found.chat_id.to_string()),
        handle: Set(found.username.map(|name| format!("@{name}"))),
        display_name: Set(Some(found.title)),
        // Telegram's file links carry the bot token, so no picture is fetched or kept.
        avatar_url: Set(None),
        access_token: Set(app.cipher.encrypt(token.as_bytes())),
        token_expires_at: Set(None),
        meta: Set({
            let mut meta = serde_json::json!({
                "chat_type": found.kind,
                "bot_id": found.bot_id,
                "bot_username": found.bot_username,
            });
            if let Some(inbox) = inbox {
                meta["inbox"] = inbox;
            }
            meta
        }),
        created_by: Set(Some(user_id)),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    // A reconnect takes the new token and the chat as it is now; `meta` is replaced whole, which
    // also clears a reconnect flag.
    let refresh = [
        social_accounts::Column::Handle,
        social_accounts::Column::DisplayName,
        social_accounts::Column::AccessToken,
        social_accounts::Column::Meta,
        social_accounts::Column::UpdatedAt,
    ];
    match save_account(&app, (t.team.id, new_id), row, refresh).await {
        Err(e) if crate::billing::is_account_limit(&e) => {
            super::billing::plan_limit(crate::billing::Limit::Accounts)
        }
        Ok((true, json)) => (StatusCode::CREATED, Json(json)).into_response(),
        Ok((false, json)) => Json(json).into_response(),
        Err(e) => internal(e, "telegram account save"),
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxSwitch {
    pub enabled: bool,
}

#[derive(Serialize, ToSchema)]
pub struct InboxState {
    pub enabled: bool,
}

/// Switches the Inbox on or off for a Telegram chat (decision 0045 in ArchBoss). On, Telegram is
/// pointed at brain's webhook (`setWebhook`; a bot has one webhook, so another chat of the same
/// bot is looked after by the same call) and what people write to the bot, and comments in the
/// channel's discussion group, arrive from then on: Telegram keeps no history, so nothing older
/// is read. Off, Telegram is told to stop (`deleteWebhook`) unless another chat of the team's
/// bot still has its inbox on. Owners and admins; off for a new chat. `422
/// inbox_needs_public_address` when `BRAIN_URL` is not a public `https` address (a private
/// self-host still publishes); `invalid_token` when Telegram no longer knows the bot;
/// `404` for an account that is not a Telegram chat of the team.
#[utoipa::path(put, path = "/connections/{id}/telegram-inbox", tag = "connections",
    params(("id" = Uuid, Path)), request_body = InboxSwitch,
    responses((status = 200, body = InboxState), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error),
        (status = 429, body = Error), (status = 502, body = Error)))]
async fn set_inbox(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
    Body(body): Body<InboxSwitch>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let account = match social_accounts::Entity::find_by_id(id)
        .filter(social_accounts::Column::TeamId.eq(t.team.id))
        .filter(social_accounts::Column::Provider.eq("telegram"))
        .one(&app.db)
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "telegram account read"),
    };
    let done = if body.enabled {
        telegram_inbox::switch_on(&app, &account).await
    } else {
        telegram_inbox::switch_off(&app, &account).await
    };
    match done {
        Ok(()) => Json(InboxState {
            enabled: body.enabled,
        })
        .into_response(),
        Err(SwitchError::NeedsPublicAddress) => reply(
            StatusCode::UNPROCESSABLE_ENTITY,
            "inbox_needs_public_address",
        ),
        Err(SwitchError::Telegram(e)) => telegram_error(e),
        Err(SwitchError::Db(e)) => internal(e, "telegram inbox switch"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(connect_telegram, set_inbox))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{Route, V1};
    vec![
        Route::post("/v1/connections/telegram", V1, connect_telegram),
        Route::put("/v1/connections/{id}/telegram-inbox", V1, set_inbox),
    ]
}
