//! The `newsletters` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::newsletters;

use super::MINUTE;

pub const NAME: &str = "newsletters";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = newsletters::tick(&app).await {
        tracing::warn!(error = %e, "newsletter tick failed");
    }
}
