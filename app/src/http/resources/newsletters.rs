//! What `newsletters` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Counts {
    /// The recipients snapshotted at the start; 0 for a draft. What is not `sent`, `failed` or
    /// `pending` was skipped: the person unsubscribed or was removed meanwhile, or the
    /// newsletter was cancelled first.
    pub total: i64,
    pub sent: i64,
    /// Never tried again: the mail provider refused it, or the send was cut off.
    pub failed: i64,
    /// Not mailed yet, the ones going out right now included.
    pub pending: i64,
}

#[derive(Serialize, ToSchema)]
pub struct Newsletter {
    pub id: Uuid,
    /// The newsletter's number, unique over every team: the address web pages use. Every `{id}` of a
    /// newsletter route takes it as well as `id`.
    pub number: i64,
    pub subject: String,
    /// Plain text: a blank line ends a paragraph, `**text**` is bold, a bare `https://`
    /// address becomes a link. Nothing else is markup; HTML is shown as typed.
    pub body: String,
    /// `draft`, `sending`, `paused`, `sent` or `cancelled`.
    pub status: String,
    /// Only while `paused`: what the mail provider said, or that 5 sends in a row failed.
    pub pause_reason: Option<String>,
    /// When a test mail of this subject and body last went out; `null` after an edit.
    pub tested_at: Option<DateTime<FixedOffset>>,
    pub counts: Counts,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    pub started_at: Option<DateTime<FixedOffset>>,
    pub finished_at: Option<DateTime<FixedOffset>>,
}
