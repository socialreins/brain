//! What `inbox_actions` answers: the shapes its handlers serialise.
use crate::services::bluesky_actions::{self as actions, Action, Viewer};
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct ActionDone {
    pub action: Action,
    /// The record made on Bluesky (a like, repost, follow or block), or a report's id.
    pub remote_id: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct LogEntry {
    pub id: Uuid,
    pub action: String,
    /// `done` or `failed`.
    pub status: String,
    /// What it acted on: a post or an account.
    pub target: String,
    /// The error code of a failed one.
    pub error: Option<String>,
    /// `delete_reply`: the reply it took down.
    pub reply_id: Option<Uuid>,
    pub done_by: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
}

crate::database::from_query_result!(LogEntry: id, action, status, target, error, reply_id, done_by, created_at);

#[derive(Serialize, ToSchema)]
pub struct Actions {
    /// The account's live state toward the item's post and author; `null` when Bluesky could
    /// not be read (`viewer_error` says why).
    pub viewer: Option<Viewer>,
    pub viewer_error: Option<&'static str>,
    /// A DM's conversation, read live; `null` for other items or when Bluesky could not be read.
    pub convo: Option<actions::Convo>,
    /// The reply is hidden from our thread, by the last hide or unhide made here.
    pub hidden: bool,
    /// Newest first.
    pub log: Vec<LogEntry>,
}
