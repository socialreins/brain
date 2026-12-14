//! What `broadcasts` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Counts {
    /// The recipients snapshotted at the start; 0 for a draft.
    pub total: i64,
    pub sent: i64,
    pub skipped: i64,
    pub failed: i64,
    /// Not sent to yet, the ones going out right now included.
    pub pending: i64,
}

#[derive(Serialize, ToSchema)]
pub struct Broadcast {
    pub id: Uuid,
    /// The broadcast's number, unique over every team: the address web pages use. Every `{id}` of a
    /// broadcast route takes it as well as `id`.
    pub number: i64,
    pub name: String,
    /// `{name}` stands for the contact's display name ("there" without a usable one).
    pub text: String,
    pub tag: String,
    /// `bluesky`, `facebook` or `instagram`; `null` for all three.
    pub platform: Option<String>,
    /// `draft`, `sending`, `paused`, `sent` or `cancelled`.
    pub status: String,
    /// Only while `paused`: what the platform said, or that 5 sends in a row failed.
    pub pause_reason: Option<String>,
    pub counts: Counts,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    pub started_at: Option<DateTime<FixedOffset>>,
    pub finished_at: Option<DateTime<FixedOffset>>,
}

#[derive(Serialize, ToSchema)]
pub struct Recipient {
    pub id: Uuid,
    /// `null`, like the three fields after it, once the contact was deleted.
    pub contact_id: Option<Uuid>,
    /// The contact's `number`; `null` with `contact_id`.
    pub contact_number: Option<i64>,
    pub display_name: Option<String>,
    pub handle: Option<String>,
    pub platform: Option<String>,
    /// `pending`, `sending` (claimed by a round), `delivering` (the send was started), `sent`,
    /// `skipped` or `failed`.
    pub status: String,
    /// Why it was not sent. Skipped: `opted_out`, `recently_messaged`, `outside_window`,
    /// `no_conversation`, `account_disconnected`, `untagged`, `dm_not_allowed`, `too_long`,
    /// `contact_gone`, `cancelled`.
    /// Failed: `interrupted` (cut off mid-send, never sent again), `internal`, or the
    /// platform's refusal, e.g. `rate_limited`, `meta_failed`, `bluesky_refused`.
    pub reason: Option<String>,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct RecipientPage {
    pub items: Vec<Recipient>,
    /// Pass as `cursor` for the next page, as it is; `null` on the last.
    pub next_cursor: Option<String>,
}
