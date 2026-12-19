//! What `chat_channels` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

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
    /// `approval_requested`, `approval_decided`, `review_answered`, `inbox_digest`.
    pub events: Vec<String>,
    /// Whether a comment digest and an approval note carry a short snippet.
    pub snippets: bool,
    /// The platform said the webhook no longer exists (`404` or `410`): nothing is sent until a
    /// test message works again, or the channel is removed and added anew.
    pub needs_reconnect: bool,
    pub created_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct ChannelTest {
    /// The platform's HTTP status; `null` when it was not reached.
    pub status: Option<u16>,
    /// `blocked_address`, `timeout` or `unreachable` when it was not reached.
    pub error: Option<String>,
}
