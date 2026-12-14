use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// The public page of a post or of its group (`http::handlers::pages`).
#[model(table = "post_pages")]
pub struct PostPage {
    pub id: Uuid,
    pub team_id: Uuid,
    /// The post's `group_id` when it has one, else its `id`: a group has one page.
    pub subject: Uuid,
    /// The page's public address: 10 characters of the team code alphabet, permanent.
    pub code: String,
    pub details: String,
    pub enabled: bool,
    /// Set by an admin: the page is not served whatever `enabled` says, and a team cannot undo it.
    pub taken_down_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
