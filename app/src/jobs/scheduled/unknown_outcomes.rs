//! A Threads, Bluesky or Mastodon post cut off midway: look at the account and settle it (`unknown_outcome`).
use std::time::Duration;

use crate::state::AppState;

pub const NAME: &str = "unknown outcomes";
pub const PERIOD: Duration = Duration::from_secs(15 * 60);

pub async fn handle(app: AppState) {
    match crate::jobs::unknown_outcome::tick(&app).await {
        Ok((0, 0)) => {}
        Ok((published, not_posted)) => {
            tracing::info!(published, not_posted, "settled unknown outcomes")
        }
        Err(e) => tracing::warn!(error = %e, "unknown outcome check failed"),
    }
}
