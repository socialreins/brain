//! What `meta` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

/// The ids to connect, from `GET /connections/meta/pick`.
#[derive(Deserialize, ToSchema)]
pub struct Picked {
    #[serde(default)]
    pub facebook: Vec<String>,
    #[serde(default)]
    pub instagram: Vec<String>,
}
