//! What `connections` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
pub struct BlueskyLogin {
    /// e.g. `alice.bsky.social`; a leading `@` is fine.
    pub handle: String,
    /// An app password from Bluesky settings, never the account password.
    pub app_password: String,
}

#[derive(Deserialize, ToSchema)]
pub struct AccountPlan {
    /// `free` (280 characters) or `paid` (25,000), or `null` to go back to what X reported.
    pub plan: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct AccountDefault {
    /// Whether the composer ticks this account for a new post.
    pub post_by_default: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct AccountSets {
    /// Sets of the current team; must include its default set.
    pub set_ids: Vec<Uuid>,
}
