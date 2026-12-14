//! What `ai_key` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AiKeyInput {
    /// `anthropic` or `openai`: the API the endpoint speaks. Without a `base_url` the key must
    /// look like that provider's (`sk-ant-`, `sk-`).
    pub provider: String,
    /// The API key, 20 to 300 visible ASCII characters (8 or more with a `base_url`).
    pub key: String,
    /// A compatible endpoint (`https://`, public host, no query), the way its SDK takes it:
    /// an Anthropic one gets `/v1/messages` added, an OpenAI one `/chat/completions`.
    pub base_url: Option<String>,
    /// The model to ask, 1 to 100 visible ASCII characters; needed with a `base_url`.
    pub model: Option<String>,
}
