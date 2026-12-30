//! What `x_inbox` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

/// What a person sets. Missing fields keep their value (the defaults for an account that never
/// had any).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct XInboxInput {
    /// Publish to this account.
    pub post: Option<bool>,
    /// Answer from this account: replies, likes, reposts and hiding.
    pub reply: Option<bool>,
    pub enabled: Option<bool>,
    pub read_dms: Option<bool>,
    /// 15 to 1440.
    pub poll_minutes: Option<i32>,
    /// $0.10 to $100 a month for this account.
    pub budget_usd: Option<f64>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionInput {
    /// `like`, `repost`, `hide` (a reply to our post) or `unhide`.
    pub action: String,
}
