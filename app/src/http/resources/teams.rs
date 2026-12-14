//! What `teams` answers: the shapes its handlers serialise.
use crate::http::requests::teams::Sender;
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Team {
    pub id: Uuid,
    pub name: String,
    /// The team's address in the web app (`/t/<code>/...`): 6 lowercase characters that never
    /// change. Not a secret; it gives no access.
    pub code: String,
    /// An address the team chose (`PATCH /team/slug`), accepted wherever the code is; `null` when it
    /// has none. Unlike the code it may change.
    pub slug: Option<String>,
    /// Posts of this team may have a public page (`PUT /posts/{id}/page`).
    pub public_pages: bool,
    /// Public pages offer a newsletter sign-up (`GET /subscribers`).
    pub newsletter: bool,
    /// Who the team's newsletters are from; `null` until set, and no newsletter is sent then.
    pub newsletter_sender: Option<Sender>,
    /// A member's scheduled posts wait for an owner or admin (`POST /posts/{id}/approve`).
    pub require_approval: bool,
    /// All of the team's automations are paused: none sends, and waiting runs end.
    pub automations_paused: bool,
    /// A like (or reaction) by a person on a reply this team sent answers the comment it answers.
    /// Off by default, and a like is not a reply.
    pub likes_answer: bool,
    /// The web app's sidebar shows the number of waiting comments on its Comments entry. On by
    /// default; every member reads it, owners and admins change it.
    pub nav_counts: bool,
    /// How often owners and admins are mailed the comments and mentions still waiting: `off`,
    /// `daily` or `weekly` (the default for every team).
    pub comment_digest: String,
    /// UTM tags for the links of the team's posts; `null` until set, which is off. A post can
    /// carry its own (`utm` of a post) over it.
    pub utm: Option<crate::services::utm::Template>,
    /// New posts of the team publish their links as short links with click counts
    /// (`short_links` of a post). Off by default; a post already made keeps its own setting.
    pub short_links: bool,
    /// The caller's role: `owner`, `admin` or `member`.
    pub role: String,
}

#[derive(Serialize, ToSchema)]
pub struct Member {
    /// The user's id.
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub role: String,
    pub joined_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct Invitation {
    pub id: Uuid,
    pub email: String,
    /// `admin` or `member`.
    pub role: String,
    /// The inviting user's id, `null` once that account is gone.
    pub invited_by: Option<Uuid>,
    pub expires_at: DateTime<FixedOffset>,
    pub created_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct InvitationPreview {
    pub team: String,
    /// The invited email; only the account with this email can accept.
    pub email: String,
    pub role: String,
    /// The inviting user's name, `null` once that account is gone.
    pub invited_by: Option<String>,
    pub expires_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct UtmPreview {
    /// The text as each network gets it when it publishes (`utm` of `PATCH /team`): tagged, or
    /// as written where the tags are off or would not fit the network's limit.
    pub previews: std::collections::BTreeMap<String, String>,
}
