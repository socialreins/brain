//! What `youtube_inbox` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

/// What a person sets. Missing fields keep their value (the defaults for a channel that never
/// had any).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct YouTubeInboxInput {
    pub enabled: Option<bool>,
    /// 10 to 1440.
    pub poll_minutes: Option<i32>,
    /// 20 to 2000.
    pub daily_units: Option<i32>,
}
