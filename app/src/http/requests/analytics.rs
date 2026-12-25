//! What `analytics` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;

#[derive(Deserialize, IntoParams, JsonSchema)]
pub struct AnalyticsQuery {
    /// The posts of one set; absent or the default set, which holds every account, gives every
    /// set's.
    pub social_set_id: Option<Uuid>,
    /// The first day, `YYYY-MM-DD` in UTC, by when a post was published. Default: 29 days
    /// before `to`.
    pub from: Option<String>,
    /// The last day, `YYYY-MM-DD` in UTC. Default: today. At most 366 days from `from`.
    pub to: Option<String>,
    /// Only the posts that carry this label (`GET /labels`).
    pub label_id: Option<Uuid>,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
pub struct BestTimesQuery {
    /// One of the platforms metrics are read from (`supported` of `GET /analytics`).
    pub platform: String,
    /// An IANA time zone, such as `Europe/Berlin`: the days and hours are read in it.
    pub tz: String,
    /// Only this set's posts; absent or the default set gives every set's.
    pub social_set_id: Option<Uuid>,
    /// Only the posts of this connected account.
    pub account_id: Option<Uuid>,
    /// `true` adds `grid`: every day and hour with a post, not only the best.
    pub grid: Option<bool>,
}
