use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// An item of a feed that was posted, or was there when the feed was added (`services::feeds`).
/// Its key is the feed and the hash together; the code reads and writes it by query, never by key.
#[model(table = "feed_items")]
pub struct FeedItem {
    #[key]
    pub guid_hash: String,
    pub feed_id: Uuid,
    /// Creates of its posts that were refused; at `feeds::MAX_TRIES` it is `seen`.
    pub failed: i32,
    /// Posted, or there when the feed was added: never posted (again).
    pub seen: bool,
    #[default]
    pub created_at: Timestamp,
}
