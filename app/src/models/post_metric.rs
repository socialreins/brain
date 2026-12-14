use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// The latest counts of one published target (`services::metrics`).
#[model]
pub struct PostMetric {
    #[key]
    pub target_id: Uuid,
    pub post_id: Uuid,
    pub team_id: Uuid,
    pub platform: String,
    pub likes: Option<i64>,
    pub comments: Option<i64>,
    pub shares: Option<i64>,
    pub views: Option<i64>,
    /// The last try, failed or not.
    pub fetched_at: Timestamp,
    /// Why the last try failed; `gone` is a post the platform does not show.
    pub error: Option<String>,
    /// Failed tries in a row; of a `gone` row, the times it was found gone.
    pub attempts: i32,
}
