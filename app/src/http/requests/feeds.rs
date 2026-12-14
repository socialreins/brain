//! What `feeds` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct FeedInput {
    /// Required: a public `https://` URL of an RSS 2.0 or Atom feed, at most 2048 characters,
    /// with no user or password in it.
    #[serde(default)]
    pub url: String,
    /// Required: a live set of the team; a set token's own.
    pub social_set_id: Option<Uuid>,
    /// Required, not empty: platforms the set has an account for. `tiktok`, `youtube` and `pinterest` are
    /// `422 platform_not_supported` (an item has no video or image).
    #[serde(default)]
    pub platforms: Vec<String>,
    /// Each post's text, 1 to 2000 characters, default `{title}\n{link}`. `{title}`, `{link}`
    /// and `{summary}` (the item's description as plain text, at most 300 characters) are
    /// filled in per item; over a platform's limit the summary is cut first, then the title,
    /// never the link.
    pub template: Option<String>,
    /// Required: `draft` (posts wait as drafts), `queue` (the set's next free queue slot, a
    /// draft when the queue has none) or `now` (published by the next scheduler round).
    #[serde(default)]
    pub mode: String,
    /// `PUT` only, default unchanged: `false` stops the checks, `true` starts them again.
    pub active: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
pub struct FeedId {
    pub id: Uuid,
}
