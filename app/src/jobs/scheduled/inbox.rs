//! The `inbox` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::inbox;

use super::MINUTE;

pub const NAME: &str = "inbox";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = inbox::tick(&app).await {
        tracing::warn!(error = %e, "inbox tick failed");
    }
}
