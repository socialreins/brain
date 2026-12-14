//! One waiting digest a team a day for comments and mentions still unanswered (`inbox_mail`):
//! the round that queues them is at 08:00 UTC, and each round also retries a refused mail.
use std::time::Duration;

use crate::state::AppState;

pub const NAME: &str = "inbox digest";
pub const PERIOD: Duration = Duration::from_secs(10 * 60);

pub async fn handle(app: AppState) {
    if let Err(e) = crate::mail::inbox_mail::digest(&app).await {
        tracing::warn!(error = %e, "inbox digest failed");
    }
}
