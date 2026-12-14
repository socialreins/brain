//! The `meta backfill` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::meta_inbox;

use super::MINUTE;

pub const NAME: &str = "meta backfill";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = meta_inbox::tick(&app).await {
        tracing::warn!(error = %e, "meta backfill tick failed");
    }
}
