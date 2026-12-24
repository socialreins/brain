//! Reads nothing until LinkedIn approved the Community Management API (`linkedin_inbox`). Members'
//! comments past their hours lose their text either way.
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "linkedin inbox";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::linkedin_inbox::purge_due(&app).await {
        tracing::warn!(error = %e, "linkedin comment purge failed");
    }
    if let Err(e) = crate::services::linkedin_inbox::tick(&app).await {
        tracing::warn!(error = %e, "linkedin inbox tick failed");
    }
}
