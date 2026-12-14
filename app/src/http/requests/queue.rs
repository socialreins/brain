//! What `queue` accepts: the bodies and queries its handlers read.
use crate::http::handlers::queue::Slot;
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct QueueInput {
    /// An IANA zone such as `Asia/Dhaka`; absent means `UTC`.
    pub time_zone: Option<String>,
    /// At most 50, each weekday and time once.
    #[serde(default)]
    pub slots: Vec<Slot>,
}
