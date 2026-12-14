//! What `subscribers` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Confirmed {
    /// Always `verified`, also when the email already was.
    pub status: String,
    /// The name of the team the email is now subscribed to.
    pub team: String,
}

#[derive(Serialize, ToSchema)]
pub struct Subscriber {
    pub id: Uuid,
    pub email: String,
    /// Whether the emailed link was confirmed. Only these should ever be mailed.
    pub confirmed: bool,
    pub subscribed_at: DateTime<FixedOffset>,
    /// When the person unsubscribed, else `null`. Never mailed while set; signing up again on
    /// a public page and confirming clears it.
    pub unsubscribed_at: Option<DateTime<FixedOffset>>,
}

#[derive(Serialize, ToSchema)]
pub struct Subscribers {
    /// Newest first, at most 5000.
    pub subscribers: Vec<Subscriber>,
    /// Every sign-up of the team, whether shown or not: the list stops at the newest 5000
    /// (`LIST_LIMIT`), so this says what that leaves out.
    pub total: u64,
}
