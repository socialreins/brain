//! What `inbox_actions` accepts: the bodies and queries its handlers read.
use crate::services::bluesky_actions::Action;
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionInput {
    pub action: Action,
    /// Must be `true`: the person was asked first.
    #[serde(default)]
    pub confirm: bool,
    /// `delete_reply`: the reply (`replies[].id` of the item) to delete.
    pub reply_id: Option<Uuid>,
    /// `report`: `spam`, `violation`, `misleading`, `sexual`, `rude` or `other`.
    pub reason_type: Option<String>,
    /// `report`: what to tell the moderators, up to 2000 characters.
    pub reason: Option<String>,
    /// `report`: report the author's account instead of the post.
    #[serde(default)]
    pub account: bool,
    /// `react`, `unreact`: one emoji.
    pub emoji: Option<String>,
}
