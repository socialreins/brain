use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A picture or video a team keeps to reuse in posts (`http::handlers::library`).
#[model(table = "media_library")]
pub struct MediaLibraryItem {
    pub id: Uuid,
    pub team_id: Uuid,
    /// A public `https://` URL; one row per team and URL.
    pub url: String,
    pub name: String,
    /// The member who added it; `None` for an API token or a removed user.
    pub created_by: Option<Uuid>,
    #[default]
    pub created_at: Timestamp,
}
