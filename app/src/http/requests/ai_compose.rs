//! What `ai_compose` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct ComposeInput {
    /// `ideas` (3 captions from the draft or a topic), `rewrite` (one version per network) or
    /// `hashtags` (up to 10 for the draft).
    pub task: String,
    /// The draft, or a topic for `ideas`; 1 to 5000 characters.
    pub text: String,
    /// The networks and the most characters each takes. `rewrite` needs 1 to 10; `ideas` keeps
    /// to the smallest limit given.
    #[serde(default)]
    pub platforms: Vec<ComposeTarget>,
}

#[derive(Deserialize, ToSchema)]
pub struct ComposeTarget {
    pub platform: String,
    /// The most characters, at least 1; more than 5000 counts as 5000.
    pub limit: usize,
}
