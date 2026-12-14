//! What `ai_settings` accepts: the bodies and queries its handlers read.
use crate::http::handlers::ai_settings::Features;
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiSettingsInput {
    pub source: String,
    /// Up to 1500 characters, no `{name}` or `{page}`; empty or null for the default.
    pub tone: Option<String>,
    pub features: Features,
    /// Learn from the team's sent replies; absent: on.
    #[serde(default = "crate::http::handlers::ai_settings::yes")]
    pub learn: bool,
    /// Up to 1000 characters; empty or null for none.
    #[serde(default)]
    pub voice: Option<String>,
}

#[derive(Deserialize, ToSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct SuggestInput {
    /// The suggestions already shown (a regenerate asks for different ones), at most 10.
    #[serde(default)]
    pub previous: Vec<String>,
    /// What a member wants changed this time ("shorter, mention the free plan"), at most 300
    /// characters; empty for none.
    #[serde(default)]
    pub feedback: String,
}
