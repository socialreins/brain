//! What `analytics` answers: the shapes its handlers serialise.
use crate::http::resources::posts::Post;
use serde::Serialize;
use utoipa::ToSchema;

/// Sums over posts; a number a platform does not give counts as 0.
#[derive(Clone, Copy, Default, Serialize, ToSchema)]
pub struct Totals {
    /// Published posts, on every platform.
    pub posts: i64,
    pub likes: i64,
    pub comments: i64,
    pub shares: i64,
    pub views: i64,
    /// Clicks on the short links of those posts (`short_links` of a post), all days together;
    /// `null` when none of them has a short link, so "no number" is not read as 0. Crawlers and
    /// link previews are not counted.
    pub clicks: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct PlatformTotals {
    pub platform: String,
    #[serde(flatten)]
    pub totals: Totals,
    /// `false`: the platform gives no metrics, so its numbers are 0.
    pub supported: bool,
}

#[derive(Serialize, ToSchema)]
pub struct DayTotals {
    /// `YYYY-MM-DD` in UTC.
    pub date: String,
    #[serde(flatten)]
    pub totals: Totals,
}

#[derive(Serialize, ToSchema)]
pub struct Analytics {
    /// The platforms metrics are read from.
    pub supported: Vec<String>,
    pub totals: Totals,
    /// Every platform with a published post in the range, by name.
    pub by_platform: Vec<PlatformTotals>,
    /// Every day of the range, oldest first, by when the post was published.
    pub by_day: Vec<DayTotals>,
    /// Up to 10 posts with the most likes, comments and shares together, the most first; a
    /// post with none is left out.
    pub top_posts: Vec<Post>,
}

#[derive(Debug, PartialEq, Serialize, ToSchema)]
pub struct Slot {
    /// 1 is Monday, 7 is Sunday.
    pub weekday: u32,
    /// 0 to 23, the hour the post went out.
    pub hour: u32,
    /// Posts in this day and hour.
    pub posts: usize,
    /// The middle post's likes, comments and shares together (a viral post cannot move it).
    pub median: f64,
}

#[derive(Serialize, ToSchema)]
pub struct BestTimes {
    pub platform: String,
    pub tz: String,
    /// Posts with numbers behind the answer.
    pub posts: usize,
    /// The first and last day of those posts, in `tz` (`YYYY-MM-DD`); null with none.
    pub from: Option<String>,
    pub to: Option<String>,
    /// The posts needed before a time is suggested.
    pub min_posts: usize,
    /// Up to 3 days and hours, best first. Empty with a `reason`.
    pub suggestions: Vec<Slot>,
    /// `too_few_posts`: under `min_posts`. `no_clear_time`: enough posts but no day and hour
    /// has 3 or more posts with a median above the median post's.
    pub reason: Option<&'static str>,
    /// With `grid=true`: every day and hour with a post, Monday first. One with under 3 posts is
    /// too thin to compare.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid: Option<Vec<Slot>>,
}
