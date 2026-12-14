//! The admins named in the console on any replica (`admins`).
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "site admins";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = app.admins.load(&app.db).await {
        tracing::warn!(error = %e, "saved admins not read");
    }
}
