//! The `metrics` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::metrics;

pub const NAME: &str = "metrics";
pub const PERIOD: Duration = Duration::from_secs(metrics::EVERY_SECS);

pub async fn handle(app: AppState) {
    if let Err(e) = metrics::tick(&app).await {
        tracing::warn!(error = %e, "metrics tick failed");
    }
}
