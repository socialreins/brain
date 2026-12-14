//! What `chat_channels` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct NewChannel {
    /// `slack` (a `https://hooks.slack.com/services/...` URL) or `discord` (a
    /// `https://discord.com/api/webhooks/...` URL).
    pub kind: String,
    /// A label for the list, 1 to 60 characters.
    pub name: String,
    /// The channel's incoming webhook URL, at most 2000 characters.
    pub url: String,
    pub events: Vec<String>,
    #[serde(default)]
    pub snippets: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct ChannelPatch {
    pub name: Option<String>,
    pub events: Option<Vec<String>>,
    pub snippets: Option<bool>,
}
