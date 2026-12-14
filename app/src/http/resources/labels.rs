//! What `labels` answers: the shapes its handlers serialise.
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

/// A label, as the team's list and every post carry it.
#[derive(Clone, Serialize, ToSchema)]
pub struct Label {
    pub id: Uuid,
    /// 1 to 30 characters, unique in the team ignoring case.
    pub name: String,
    /// `gray`, `red`, `orange`, `yellow`, `green`, `teal`, `blue` or `purple`.
    pub color: String,
}
