//! What `labels` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct LabelInput {
    /// Required: trimmed, 1 to 30 characters, no control characters.
    #[serde(default)]
    pub name: String,
    /// One of `gray` (the default), `red`, `orange`, `yellow`, `green`, `teal`, `blue` or
    /// `purple`.
    pub color: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct PostLabels {
    /// Every label the post carries from now on: up to 10 labels of the team, each once. `[]`
    /// takes them all off.
    #[serde(default)]
    pub label_ids: Vec<Uuid>,
}
