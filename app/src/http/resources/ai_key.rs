//! What `ai_key` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct AiKey {
    /// `anthropic` or `openai`: the API the endpoint speaks.
    pub provider: String,
    /// A compatible endpoint's base URL; null for the provider's own.
    pub base_url: Option<String>,
    /// The model; null for ours (`ai::ANTHROPIC_MODEL`, `ai::OPENAI_MODEL`).
    pub model: Option<String>,
    /// The last 4 characters of the key.
    pub last4: String,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct AiKeyTest {
    /// The endpoint answered with text.
    pub ok: bool,
    /// The endpoint's HTTP status when it refused (401 is a wrong key, 404 often a wrong model
    /// or base URL); null when it never answered.
    pub status: Option<u16>,
    pub model: Option<String>,
}
