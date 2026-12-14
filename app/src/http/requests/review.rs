//! What `review` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
pub struct NewLinkInput {
    /// What the client sees as the page's title: 1 to 60 characters.
    #[serde(default)]
    pub name: String,
    /// 1 to 50 drafts or scheduled posts of the team.
    #[serde(default)]
    pub post_ids: Vec<Uuid>,
    /// 1 to 90, default 14.
    pub expires_in_days: Option<i64>,
}

#[derive(Deserialize, ToSchema)]
pub struct DecisionInput {
    /// `approved` or `changes`.
    #[serde(default)]
    pub decision: String,
    /// The `version` of the post the client was looking at.
    #[serde(default)]
    pub version: String,
    /// At most 1000 characters; required for `changes`.
    pub comment: Option<String>,
}
