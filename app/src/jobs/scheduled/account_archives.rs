//! A disconnected account's kept history is deleted after 30 days (`account_archive`).
use std::time::Duration;

use crate::state::AppState;

pub const NAME: &str = "account archives";
pub const PERIOD: Duration = Duration::from_secs(3600);

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::account_archive::purge(&app).await {
        tracing::warn!(error = %e, "account archive purge failed");
    }
}
