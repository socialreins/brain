//! Items whose automations never finished (`automations::sweep`): a round of its own, because one
//! network that hangs may keep it for minutes.
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "automation sweep";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::automations::sweep(&app).await {
        tracing::warn!(error = %e, "automation sweep failed");
    }
}
