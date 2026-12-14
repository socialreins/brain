//! What `idempotency` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;

/// What an `Idempotency-Key` stored.
#[derive(Serialize, ToSchema)]
pub struct Record {
    pub key: String,
    pub method: String,
    /// Relative to the `/v1` server URL, e.g. `/posts`.
    pub path: String,
    /// `done` once the answer is stored; `in_progress` while the first request runs (or was lost
    /// to a crash, which a retry with the same key then runs again after 10 minutes).
    pub status: String,
    /// The stored HTTP status; `null` while `in_progress`.
    pub response_status: Option<u16>,
    /// The stored JSON body, e.g. the created post or post group with its ids; `null` while
    /// `in_progress`, or when the answer had no JSON body (a `204`).
    #[schema(value_type = Option<Object>)]
    pub response_body: Option<serde_json::Value>,
    pub created_at: DateTime<FixedOffset>,
    /// When the key is forgotten, 30 days after `created_at`.
    pub expires_at: DateTime<FixedOffset>,
}
