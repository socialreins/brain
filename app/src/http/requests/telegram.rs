//! What `telegram` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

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

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxSwitch {
    pub enabled: bool,
}
