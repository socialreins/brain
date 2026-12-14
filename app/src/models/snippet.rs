use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A saved caption, hashtag set or inbox reply of a team (`http::handlers::library`).
#[model]
pub struct Snippet {
    pub id: Uuid,
    pub team_id: Uuid,
    /// `caption`, `hashtags` or `reply` (a saved inbox reply).
    pub kind: String,
    /// Unique per team and kind, ignoring case.
    pub name: String,
    pub body: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
