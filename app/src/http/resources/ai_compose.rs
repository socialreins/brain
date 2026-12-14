//! What `ai_compose` answers: the shapes its handlers serialise.
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct ComposeSuggestion {
    /// The network a rewrite is for; null for an idea or the hashtags.
    pub platform: Option<String>,
    pub text: String,
}

#[derive(Serialize, ToSchema)]
pub struct Composed {
    pub suggestions: Vec<ComposeSuggestion>,
    /// Rewrites the model got wrong (over the limit, or a link the draft does not hold), left out.
    pub dropped: Vec<String>,
    pub provider: String,
    pub model: String,
}
