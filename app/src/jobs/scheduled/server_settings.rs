//! The settings saved in the console on any replica (`settings`).
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "server settings";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = app.settings.load(&app.db).await {
        tracing::warn!(error = %e, "saved settings not read");
    }
}
