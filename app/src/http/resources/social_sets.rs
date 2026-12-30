//! What `social_sets` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct SocialSet {
    pub id: Uuid,
    pub name: String,
    /// The team's pinned default set: holds every account, cannot be deleted.
    pub is_default: bool,
    pub account_ids: Vec<Uuid>,
    pub account_count: usize,
    /// The zone of the set's posting queue, an IANA name: `UTC` until one is saved. Null on a deleted set.
    pub time_zone: Option<String>,
    /// How many weekly slots that queue has. Null on a deleted set.
    pub slot_count: Option<usize>,
    pub created_at: DateTime<FixedOffset>,
    /// Set on deleted sets (`?deleted=true`); restorable for 30 days from then.
    pub deleted_at: Option<DateTime<FixedOffset>>,
}
