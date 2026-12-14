//! One mail a day to `ADMIN_EMAILS` at 08:00 Dhaka; the day's record in `rate_limit_hits`
//! keeps a restart from mailing twice.
use std::time::Duration;

use crate::state::AppState;

pub const NAME: &str = "operator digest";
pub const PERIOD: Duration = Duration::from_secs(10 * 60);

pub async fn handle(app: AppState) {
    match crate::mail::operator_digest::tick(&app).await {
        Ok(crate::mail::operator_digest::Outcome::Sent(n)) => {
            tracing::info!(admins = n, "operator digest mailed")
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "operator digest failed"),
    }
}
