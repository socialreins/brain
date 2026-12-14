//! What `webhooks` answers: the shapes its handlers serialise.
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct Webhook {
    pub url: String,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct NewWebhookReply {
    pub webhook: Webhook,
    /// The signing secret. Shown once, never again.
    pub secret: String,
}

#[derive(Serialize, ToSchema)]
pub struct PingReply {
    /// The receiver's HTTP status; `null` when it was not reached.
    pub status: Option<u16>,
    /// `blocked_address`, `timeout` or `unreachable` when it was not reached.
    pub error: Option<String>,
}
