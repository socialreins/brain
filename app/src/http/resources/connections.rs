//! What `connections` answers: the shapes its handlers serialise.
use crate::jobs::expiry::Status;
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Connection {
    pub id: Uuid,
    /// `bluesky`, later `facebook`, `instagram`, `threads`, `linkedin`, `x`, ...
    pub provider: String,
    /// The platform's id for the account, e.g. a Bluesky DID.
    pub external_id: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub token_expires_at: Option<DateTime<FixedOffset>>,
    /// The app password may read and send DMs. On Bluesky that needs an app password made with
    /// "Allow access to your direct messages"; without it comments and mentions still arrive.
    /// Checked on connect and again on every inbox poll.
    pub dm_access: bool,
    /// Facebook and Instagram: why Meta did not subscribe the Page to webhooks when it was
    /// connected, so its comments and messages do not arrive until it is connected again. Absent
    /// when the subscription worked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_error: Option<String>,
    /// A publish, a renewal or the inbox found the platform refusing the account's token, so it
    /// must be connected again. Absent otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reconnect: bool,
    /// Threads and Mastodon: reading replies was refused because the account was connected without that
    /// permission, so replies do not reach the inbox until it is connected again (the web says
    /// "reconnect to enable replies"). Absent otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub replies_denied: bool,
    /// X: publishing to the account is switched off (a newly connected one starts so). Absent
    /// otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub posting_off: bool,
    /// X: the account may post 25,000 weighted characters instead of 280: the user's `plan`
    /// when set, else what X reported (learned at connect, or at the next token renewal for an
    /// older account). Absent otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub long_posts: bool,
    /// X: whether X itself reported a paid plan (`true` or `false`), whatever the user's `plan`
    /// says. Absent when X reported nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_long_posts: Option<bool>,
    /// X: the user's setting, `free` or `paid`, which decides `long_posts` when present. Absent
    /// when unset, so what X reported decides.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Pinterest: the board a pin goes to when its post names none (`PUT
    /// /connections/{id}/pinterest`), and its name. Absent when none is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_board_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_board_name: Option<String>,
    /// Mastodon: the account's server's limits for a status, read at connect and daily. Absent
    /// for other networks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mastodon_limits: Option<crate::services::connectors::mastodon::Limits>,
    /// Telegram: whether the inbox is on for the chat (`PUT /connections/{id}/telegram-inbox`).
    /// Absent for other networks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telegram_inbox: Option<bool>,
    /// `ok`; `expiring` when the token ends within 7 days and nothing renews it (the end is
    /// `token_expires_at`); `reconnect` when it expired or the platform refused it. Connect the
    /// account again (the provider's connect link) to clear either.
    pub status: Status,
    /// The composer ticks the account for a new post. On for a new account; an owner or admin
    /// turns it off with `PUT /connections/{id}/default`.
    pub post_by_default: bool,
    /// The social sets holding the account; the team's default set is always one of them.
    pub set_ids: Vec<Uuid>,
    pub created_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct Provider {
    /// `bluesky`, `meta`, `threads`, `linkedin` (profiles), `linkedin-pages` (Company Pages), `x`, `tiktok`, `youtube`, `pinterest`, `telegram` or `mastodon`.
    pub provider: String,
    /// Whether this install has the provider's app credentials; Bluesky and `telegram` (the
    /// team's own bot, `POST /connections/telegram`) need none.
    pub configured: bool,
}
