//! Which X accounts are due, and how often, is the account's own setting (`x_inbox`).
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "x inbox";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::x_inbox::tick(&app).await {
        tracing::warn!(error = %e, "x inbox tick failed");
    }
}
