//! The once-a-day look for a newer release, only while an admin switched it on (`services::updates`).
use std::time::Duration;

use crate::state::AppState;

pub const NAME: &str = "update check";
/// Looks hourly whether a day has passed; the request itself is at most once a day.
pub const PERIOD: Duration = Duration::from_secs(60 * 60);

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::updates::check(&app).await {
        tracing::warn!(error = %e, "the look for a newer release failed");
    }
}
