//! What `views` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

#[derive(Deserialize, IntoParams)]
pub struct ViewQuery {
    /// `comments` or `inbox`.
    pub scope: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewInput {
    /// `comments` or `inbox`.
    pub scope: String,
    /// 1 to 60 characters after trimming; unique per page ignoring case.
    pub name: String,
    #[serde(default = "no_filters")]
    #[schema(value_type = Object)]
    pub filters: serde_json::Value,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewChange {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub filters: Option<serde_json::Value>,
    /// `true` makes it the default (any other default stops being one); `false` leaves the page
    /// with no default.
    #[serde(default)]
    pub is_default: Option<bool>,
}

fn no_filters() -> serde_json::Value {
    serde_json::json!({})
}
