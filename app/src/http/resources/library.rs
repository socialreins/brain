//! What `library` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct MediaItem {
    pub id: Uuid,
    pub url: String,
    pub name: String,
    pub created_at: DateTime<FixedOffset>,
    /// The member who added it; `null` when an API token did, or the user is gone.
    pub created_by: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct MediaPage {
    /// Newest first.
    pub items: Vec<MediaItem>,
    /// Pass as `cursor` for the next page; `null` on the last.
    pub next_cursor: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct Snippet {
    pub id: Uuid,
    /// `caption`, `hashtags` or `reply` (a saved inbox reply).
    pub kind: String,
    pub name: String,
    pub body: String,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct SnippetList {
    /// By name, ignoring case.
    pub items: Vec<Snippet>,
}
