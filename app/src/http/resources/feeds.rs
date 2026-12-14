//! What `feeds` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Feed {
    pub id: Uuid,
    pub url: String,
    pub social_set_id: Uuid,
    /// The platforms each new item is posted to.
    pub platforms: Vec<String>,
    pub template: String,
    /// `draft`, `queue` or `now`.
    pub mode: String,
    /// `false`: not checked. Set by `PUT`, and by brain after 10 failed checks in a row.
    pub active: bool,
    pub last_checked_at: Option<DateTime<FixedOffset>>,
    /// Why the last check failed, or what it could not post; `null` when all went well.
    pub last_error: Option<String>,
    /// Items the feed has made posts of.
    pub items_posted: i32,
    pub created_at: DateTime<FixedOffset>,
}
