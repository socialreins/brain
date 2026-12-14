use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A comment or mention a team keeps as a quote to reuse (`http::handlers::testimonials`).
#[model]
pub struct Testimonial {
    pub id: Uuid,
    pub team_id: Uuid,
    /// The comment or mention it was copied from; `None` once the item is purged or removed.
    pub inbox_item_id: Option<Uuid>,
    /// The person behind the words, when they are a contact of the team.
    pub contact_id: Option<Uuid>,
    /// The words, kept as its own copy so a purged item never empties it.
    pub text: String,
    pub author_name: Option<String>,
    pub author_handle: Option<String>,
    pub platform: Option<String>,
    pub source_url: Option<String>,
    /// `not_asked`, `granted` or `declined`: whether the person agreed to it being published again.
    #[default]
    pub permission: String,
    /// On the team's public wall (`/wall/<team>`). Only ever true while `permission` is `granted`.
    #[default]
    pub published: bool,
    /// When it went on the wall; kept while it stays on.
    pub published_at: Option<Timestamp>,
    pub note: Option<String>,
    /// The member who added it; `None` for an API token or a removed user.
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
