use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A saved view of a team's inbox: the accounts and filters that pick its items
/// (`http::handlers::inbox`).
#[model(table = "inboxes")]
pub struct Inbox {
    pub id: Uuid,
    /// The number web addresses use: one counter over every team, set by the column's identity.
    #[default]
    pub number: i64,
    pub team_id: Uuid,
    pub name: String,
    /// The team's "All" inbox: no filters, cannot be changed or deleted.
    #[default]
    pub is_all: bool,
    /// `inbox::Filters` as JSON.
    pub filters: serde_json::Value,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
