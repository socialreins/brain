//! What `x_inbox` answers: the shapes its handlers serialise.
use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct Limits {
    pub min_poll_minutes: i32,
    pub max_poll_minutes: i32,
    pub default_poll_minutes: i32,
    pub min_budget_usd: f64,
    pub max_budget_usd: f64,
    pub default_budget_usd: f64,
}

#[derive(Serialize, ToSchema)]
pub struct Estimate {
    /// A new mention or reply: the post and, once a day, its author.
    pub per_mention_usd: f64,
    /// A new DM: the event and, once a day, its sender.
    pub per_dm_usd: f64,
    /// A month in which nothing new comes: free for mentions, about this for DMs.
    pub idle_month_usd: f64,
    /// This month's spending carried to the month's end, never over the budget.
    pub projected_month_usd: f64,
}

/// An X account's inbox settings and state.
#[derive(Serialize, ToSchema)]
pub struct XInbox {
    /// Publishing to the account is on. Off for a newly connected account.
    pub post: bool,
    /// Replies, likes, reposts and hiding from the account are on. Off for a new one.
    pub reply: bool,
    /// Off until a person turns it on: nothing is read, and nothing spent, before that.
    pub enabled: bool,
    pub read_dms: bool,
    /// Minutes between reads.
    pub poll_minutes: i32,
    pub budget_usd: f64,
    /// Counted against the budget this calendar month (UTC).
    pub spent_usd: f64,
    /// Why polling stopped: `credits`, `usage_capped`, `budget` or `errors`; empty when it runs.
    pub paused: Option<String>,
    /// What the pause means and what to do.
    pub message: Option<String>,
    pub last_error: Option<String>,
    pub last_read_at: Option<DateTime<Utc>>,
    /// The token was granted DM permission: false for an account connected before the inbox
    /// existed, which reconnects to read and send DMs.
    pub can_read_dms: bool,
    pub can_like: bool,
    pub can_hide: bool,
    /// X refused the account's token: connect it again.
    pub reconnect: bool,
    /// With billing on, the team's X credits pay too: 1 per reply, DM or action, and 1 for
    /// every `reads_per_credit` items read.
    pub credits: bool,
    pub reads_per_credit: i32,
    pub estimate: Estimate,
    pub limits: Limits,
}
