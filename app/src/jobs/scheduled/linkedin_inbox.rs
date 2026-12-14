//! Does nothing until LinkedIn approved the Community Management API (`linkedin_inbox`).
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "linkedin inbox";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::linkedin_inbox::tick(&app).await {
        tracing::warn!(error = %e, "linkedin inbox tick failed");
    }
}
