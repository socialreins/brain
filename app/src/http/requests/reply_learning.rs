//! What `reply_learning` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LineInput {
    /// A new text: one plain sentence of 1 to 200 characters, with no link, address or
    /// @handle the level's instructions and rules do not hold. The line is the team's from
    /// then on (`edited`): no run rewords it.
    #[serde(default)]
    pub text: Option<String>,
    /// Pin or unpin: a pinned line is kept untouched by every run.
    #[serde(default)]
    pub pinned: Option<bool>,
    /// `right`, `wrong` or `none`, for the next run.
    #[serde(default)]
    pub verdict: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleInput {
    /// `off`, `weekly` or `daily`.
    pub schedule: String,
}
