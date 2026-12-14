//! What `tasks` accepts: the bodies and queries its handlers read.
use chrono::{DateTime, FixedOffset};
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct CountsQuery {
    /// The IANA zone today is counted in, for example `Europe/Berlin`. UTC without it.
    pub tz: Option<String>,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct TaskQuery {
    /// `open` (default), `done` or `all`.
    pub status: Option<String>,
    /// A member's id, or `me`.
    pub assignee: Option<String>,
    /// `overdue` (past its due time), `today`, `week` (the next 7 days) or `none` (no due date).
    /// Today and week are the days of `tz`, UTC without it.
    pub due: Option<String>,
    /// `due` (default: due first, the undated last) or `newest`.
    pub order: Option<String>,
    /// The IANA zone the due filters count days in, for example `Europe/Berlin`.
    pub tz: Option<String>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskInput {
    /// Trimmed, 1 to 200 characters.
    pub title: String,
    /// Trimmed, at most 5000 characters; blank is none.
    pub notes: Option<String>,
    /// A member of the team, else `422 invalid_assignee`.
    pub assignee_id: Option<Uuid>,
    /// When it is due, an RFC 3339 time. Sent by the web app as the end of the chosen day.
    pub due_at: Option<DateTime<FixedOffset>>,
    /// The comment or message it came from; one of another team's is `404 not_found`.
    pub inbox_item_id: Option<Uuid>,
    /// The post it came from; one of another team's is `404 not_found`.
    pub post_id: Option<Uuid>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskChange {
    /// Trimmed, 1 to 200 characters.
    pub title: Option<String>,
    /// Trimmed, at most 5000 characters; blank or `null` clears it.
    pub notes: Option<Option<String>>,
    /// A member of the team, else `422 invalid_assignee`; `null` unassigns it.
    pub assignee_id: Option<Option<Uuid>>,
    /// An RFC 3339 time, or `null` to take the due date away.
    pub due_at: Option<Option<DateTime<FixedOffset>>>,
    /// `open` or `done`. `done` sets `completed_at`; `open` clears it.
    pub status: Option<String>,
}
