//! The `webhooks` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::webhooks;

use super::MINUTE;

pub const NAME: &str = "webhooks";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = webhooks::tick(&app).await {
        tracing::warn!(error = %e, "webhook tick failed");
    }
}
