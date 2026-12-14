//! What `testimonials` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Testimonial {
    pub id: Uuid,
    /// The comment or mention it was copied from; `null` once that item is gone.
    pub inbox_item_id: Option<Uuid>,
    pub contact_id: Option<Uuid>,
    pub text: String,
    pub author_name: Option<String>,
    pub author_handle: Option<String>,
    pub platform: Option<String>,
    pub source_url: Option<String>,
    /// `not_asked`, `granted` or `declined`.
    pub permission: String,
    /// On the team's public wall (`/wall/<team>`). Only ever true while `permission` is
    /// `granted`.
    pub published: bool,
    /// When it went on the wall; `null` while it is off.
    pub published_at: Option<DateTime<FixedOffset>>,
    pub note: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct TestimonialPage {
    /// Newest first.
    pub items: Vec<Testimonial>,
    /// Pass as `cursor` for the next page; `null` on the last.
    pub next_cursor: Option<Uuid>,
}

/// One quote as the wall shows it: the words, who said them, the network and when it went on.
/// Never the source link, the note, the contact or any of our ids.
#[derive(Serialize, ToSchema)]
pub struct WallQuote {
    pub text: String,
    pub author_name: Option<String>,
    pub author_handle: Option<String>,
    pub platform: Option<String>,
    pub published_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct Wall {
    /// The team's name.
    pub team: String,
    /// Newest first.
    pub items: Vec<WallQuote>,
}
