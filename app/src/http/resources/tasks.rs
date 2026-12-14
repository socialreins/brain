//! What `tasks` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Task {
    pub id: Uuid,
    pub title: String,
    pub notes: Option<String>,
    /// `open` or `done`.
    pub status: String,
    /// A member of the team; `null` for nobody, or one who has since left.
    pub assignee_id: Option<Uuid>,
    pub due_at: Option<DateTime<FixedOffset>>,
    /// The comment or message it came from; `null` once that item is gone.
    pub inbox_item_id: Option<Uuid>,
    /// The post it came from; `null` once that post is gone.
    pub post_id: Option<Uuid>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
    /// When it was completed; `null` while it is open.
    pub completed_at: Option<DateTime<FixedOffset>>,
}

#[derive(Serialize, ToSchema)]
pub struct TaskPage {
    /// Due first, unless `order=newest`.
    pub items: Vec<Task>,
    /// Pass as `cursor` for the next page; `null` on the last.
    pub next_cursor: Option<Uuid>,
}

/// What the Tasks chips count, in one answer. Each number is the length of the list its chip
/// opens: the same filters, the same day boundaries, the same reader's zone.
#[derive(Serialize, ToSchema)]
pub struct TaskCounts {
    /// Open tasks, the chip's own list.
    pub open: i64,
    pub done: i64,
    /// Open and past its due time.
    pub overdue: i64,
    /// Open, due on the reader's today; counted in `tz`, UTC without it.
    pub due_today: i64,
    /// Open and given to the reader; `0` for a token, which is no person.
    pub mine_open: i64,
}
