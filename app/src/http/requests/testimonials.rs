//! What `testimonials` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct TestimonialQuery {
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct TestimonialInput {
    /// The comment or mention to keep. A DM or quiet activity is `422 not_a_comment`, and one
    /// already saved is `409 already_testimonial`.
    pub inbox_item_id: Uuid,
    /// The quote; absent or blank: the item's own text. Trimmed, 1 to 5000 characters.
    pub text: Option<String>,
    /// Trimmed, at most 1000 characters; blank is none.
    pub note: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestimonialChange {
    /// Trimmed, 1 to 5000 characters.
    pub text: Option<String>,
    /// Trimmed, at most 1000 characters; blank clears it.
    pub note: Option<String>,
    /// `not_asked`, `granted` or `declined`.
    pub permission: Option<String>,
    /// On the team's public wall. `true` needs `granted` (this request's permission or the one it
    /// already has), else `422 not_granted`. Moving the permission away from `granted` takes it
    /// off the wall.
    pub published: Option<bool>,
}
