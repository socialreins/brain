//! What `broadcasts` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BroadcastInput {
    /// 1 to 80 characters after trimming.
    pub name: String,
    /// 1 to 1000 characters after trimming, counting each `{name}` as 64. To Instagram (or every platform)
    /// at most 1000 bytes too, counting each `{name}` as 256.
    pub text: String,
    /// A contact tag, trimmed and lowercased.
    pub tag: String,
    /// `bluesky`, `facebook` or `instagram`; absent or `null` for all three.
    #[serde(default)]
    pub platform: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SendInput {
    /// The `reachable` of the preview the sender saw.
    pub confirm_total: u64,
}

#[derive(Deserialize, IntoParams)]
pub struct RecipientQuery {
    /// `pending`, `sending`, `delivering`, `sent`, `skipped` or `failed`.
    pub status: Option<String>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
}
