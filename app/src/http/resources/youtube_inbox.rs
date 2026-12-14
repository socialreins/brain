//! What `youtube_inbox` answers: the shapes its handlers serialise.
use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct Limits {
    pub min_poll_minutes: i32,
    pub max_poll_minutes: i32,
    pub default_poll_minutes: i32,
    pub min_daily_units: i32,
    pub max_daily_units: i32,
    pub default_daily_units: i32,
}

/// A YouTube channel's inbox settings and state.
#[derive(Serialize, ToSchema)]
pub struct YouTubeInbox {
    /// Off until a person turns it on: nothing is read, and no quota used, before that.
    pub enabled: bool,
    /// Minutes between reads.
    pub poll_minutes: i32,
    /// Quota units this channel may spend reading in one Pacific day.
    pub daily_units: i32,
    /// Spent reading today (Pacific time).
    pub units_today: i32,
    /// Spent today on replies, moderation and deletes (50 units each): shown, not limited.
    pub write_units_today: i32,
    /// Why polling stopped: `budget`, `quota` or `errors`; empty when it runs.
    pub paused: Option<String>,
    /// What the pause means and what to do.
    pub message: Option<String>,
    pub last_error: Option<String>,
    pub last_read_at: Option<DateTime<Utc>>,
    /// YouTube refused the channel's token: connect it again.
    pub reconnect: bool,
    /// The channel was connected without the permission comments need (`youtube.force-ssl`):
    /// connect it again. False when it has it, or when the grant was not recorded.
    pub reconnect_for_comments: bool,
    /// Every channel together has used the share of YouTube's quota the inbox may use today, so
    /// nothing is read until midnight Pacific time.
    pub shared_exhausted: bool,
    /// What reading costs: about this many units a day when nothing new comes.
    pub idle_units_per_day: i32,
    /// What a reply, a moderation call or a delete costs.
    pub write_units: i32,
    pub limits: Limits,
}
