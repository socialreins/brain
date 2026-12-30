//! The `automation flows` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::automations;

use super::MINUTE;

pub const NAME: &str = "automation flows";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = automations::begin(&app).await {
        tracing::warn!(error = %e, "automation flow tick failed");
    }
}
