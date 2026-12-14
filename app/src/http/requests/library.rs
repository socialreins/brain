//! What `library` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct MediaQuery {
    /// Case-insensitive search in the name and the URL; blank means none. At most 2048
    /// characters.
    pub q: Option<String>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct MediaInput {
    /// A public `https://` URL, at most 2048 bytes, with no user or password in it.
    #[serde(default)]
    pub url: String,
    /// Trimmed, at most 100 characters; absent or blank: the URL's last path segment, decoded
    /// (the host when the path is empty), cut to 100 characters.
    pub name: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct MediaName {
    /// Trimmed, 1 to 100 characters.
    #[serde(default)]
    pub name: String,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct SnippetQuery {
    /// `caption`, `hashtags` or `reply`; all when absent.
    pub kind: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct SnippetInput {
    /// Required: `caption`, `hashtags` or `reply` (a saved inbox reply).
    #[serde(default)]
    pub kind: String,
    /// Required: trimmed, 1 to 80 characters, unique per team and kind ignoring case.
    #[serde(default)]
    pub name: String,
    /// Required: 1 to 5000 characters, not blank, kept as sent.
    #[serde(default)]
    pub body: String,
}
