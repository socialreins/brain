use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A to-do of a team, next to its inbox (`http::handlers::tasks`).
#[model(table = "tasks")]
pub struct Task {
    pub id: Uuid,
    pub team_id: Uuid,
    /// 1 to 200 characters, trimmed.
    pub title: String,
    pub notes: Option<String>,
    /// `open` or `done`.
    #[default]
    pub status: String,
    /// A member of the team; `None` once they leave the team or their account is deleted.
    pub assignee_id: Option<Uuid>,
    pub due_at: Option<Timestamp>,
    /// The comment or message it came from; `None` once that item is gone.
    pub inbox_item_id: Option<Uuid>,
    /// The post it came from; `None` once that post is gone.
    pub post_id: Option<Uuid>,
    /// The member who made it; `None` for an API token or a removed user.
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// When it was completed; cleared when it is opened again.
    pub completed_at: Option<Timestamp>,
}
