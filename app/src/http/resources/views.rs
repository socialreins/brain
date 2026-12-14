//! What `views` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct View {
    pub id: Uuid,
    pub scope: String,
    pub name: String,
    /// The page's filters as short strings, for example `{"network": "x", "state": "open"}`.
    #[schema(value_type = Object)]
    pub filters: serde_json::Value,
    /// Applied when the page opens with no filters; one at most per page.
    pub is_default: bool,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
}
