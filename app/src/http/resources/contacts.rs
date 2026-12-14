//! What `contacts` answers: the shapes its handlers serialise.
use crate::http::resources::inbox::Item;
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Contact {
    pub id: Uuid,
    /// The contact's number, unique over every team: the address web pages use. Every `{id}` of a
    /// contact route takes it as well as `id`.
    pub number: i64,
    pub platform: String,
    /// The platform's id of the person, e.g. a Bluesky DID.
    pub external_id: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    /// Kept from an import; no inbox item sets it.
    pub email: Option<String>,
    pub avatar_url: Option<String>,
    /// By name.
    pub tags: Vec<String>,
    pub notes: Option<String>,
    /// Never sent a broadcast: they wrote `stop` or `unsubscribe` (`start` clears it), or a
    /// member set it. Automations do not look at it. It is kept for the person, so it outlives
    /// a deleted contact.
    pub opted_out: bool,
    /// When their oldest and newest stored inbox items came.
    pub first_seen_at: DateTime<FixedOffset>,
    pub last_seen_at: DateTime<FixedOffset>,
    /// Their inbox items, of every kind.
    pub items_count: i64,
}

#[derive(Serialize, ToSchema)]
pub struct ContactDetail {
    #[serde(flatten)]
    pub contact: Contact,
    /// Their 20 latest inbox items, newest first.
    pub recent: Vec<Item>,
}

#[derive(Serialize, ToSchema)]
pub struct ContactPage {
    /// Newest `last_seen_at` first.
    pub items: Vec<Contact>,
    /// Pass as `cursor` for the next page, as it is; `null` on the last.
    pub next_cursor: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct TagCount {
    pub tag: String,
    /// Contacts of the team that have it.
    pub count: i64,
}

#[derive(Serialize, ToSchema)]
pub struct InvalidRow {
    /// Its place in `rows`: 1 for the first row under the header.
    pub row: usize,
    /// `handle_required`, `invalid_handle`, `invalid_tag` or `too_many_tags`. Nothing was
    /// written for this row.
    pub reason: String,
}

#[derive(Serialize, ToSchema)]
pub struct ImportSummary {
    /// Contacts made new.
    pub created: usize,
    /// Rows that matched a contact with their handle: its name took the row's, or kept its own
    /// when the row had none, and its tags gained the row's.
    pub updated: usize,
    /// Rows whose handle another row of the file had already named.
    pub skipped: usize,
    /// Rows left out, with their numbers and why.
    pub invalid: Vec<InvalidRow>,
}
