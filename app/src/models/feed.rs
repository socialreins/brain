use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// An RSS or Atom feed of a team that posts its new items on its own (`services::feeds`).
#[model(table = "feeds")]
pub struct Feed {
    pub id: Uuid,
    pub team_id: Uuid,
    pub social_set_id: Uuid,
    pub url: String,
    /// The platforms each new item is posted to, as a JSON array of names.
    pub platforms: serde_json::Value,
    pub template: String,
    /// `draft`, `queue` or `now`.
    pub mode: String,
    #[default]
    pub active: bool,
    /// The feed's last `ETag` and `Last-Modified`, sent back so an unchanged feed answers `304`.
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub last_checked_at: Option<Timestamp>,
    pub last_error: Option<String>,
    /// Failed checks in a row.
    #[default]
    pub failures: i32,
    #[default]
    pub items_posted: i32,
    /// The member who added it, whose posts its items become; `None` for an API token.
    pub created_by: Option<Uuid>,
    #[default]
    pub created_at: Timestamp,
}
