//! Which Threads accounts are due (every 5 minutes, or at once after a webhook hint) is
//! decided by the account's own stamps (`threads_inbox`).
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "threads inbox";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::threads_inbox::tick(&app).await {
        tracing::warn!(error = %e, "threads inbox tick failed");
    }
}
