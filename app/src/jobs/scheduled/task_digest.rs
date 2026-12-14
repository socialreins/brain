//! One reminder a person a day for tasks due today or overdue (`task_mail`): the round that
//! queues them is at 08:00 UTC, and each round also retries a mail the provider refused.
use std::time::Duration;

use crate::state::AppState;

pub const NAME: &str = "task digest";
pub const PERIOD: Duration = Duration::from_secs(10 * 60);

pub async fn handle(app: AppState) {
    if let Err(e) = crate::mail::task_mail::digest(&app).await {
        tracing::warn!(error = %e, "task digest failed");
    }
}
