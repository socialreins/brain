//! The `feeds` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::feeds;

pub const NAME: &str = "feeds";
pub const PERIOD: Duration = Duration::from_secs(feeds::EVERY_SECS as u64);

pub async fn handle(app: AppState) {
    if let Err(e) = feeds::tick(&app).await {
        tracing::warn!(error = %e, "feed tick failed");
    }
}
