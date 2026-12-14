//! What `social_sets` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

#[derive(Deserialize, ToSchema)]
pub struct SetName {
    /// 1 to 60 characters after trimming, no control characters, unique among the team's live
    /// sets in any case.
    pub name: String,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
pub struct ListQuery {
    /// `true`: the deleted sets that can still be restored, instead of the live ones.
    #[serde(default)]
    pub deleted: bool,
}
