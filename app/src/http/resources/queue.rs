//! What `queue` answers: the shapes its handlers serialise.
use crate::http::handlers::queue::Slot;
use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct Queue {
    pub time_zone: String,
    /// By weekday, then time.
    pub slots: Vec<Slot>,
    /// The next 10 slot times, of either kind, that are in the future and hold no scheduled post
    /// of the set.
    pub next: Vec<DateTime<Utc>>,
    /// Like `next`, for the primary slots only.
    pub next_primary: Vec<DateTime<Utc>>,
    /// Like `next`, for the secondary slots only.
    pub next_secondary: Vec<DateTime<Utc>>,
}
