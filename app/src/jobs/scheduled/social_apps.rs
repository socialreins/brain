//! The social apps an admin saves on any replica (`provider_apps`).
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "social apps";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = app.connectors.provider_apps.load(&app.db).await {
        tracing::warn!(error = %e, "saved social apps not read");
    }
}
