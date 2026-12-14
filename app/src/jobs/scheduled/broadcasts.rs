//! The `broadcasts` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::broadcasts;

use super::MINUTE;

pub const NAME: &str = "broadcasts";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = broadcasts::tick(&app).await {
        tracing::warn!(error = %e, "broadcast tick failed");
    }
}
