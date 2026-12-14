//! Mail about a comment, mention or DM given to someone (`inbox_mail`), queued by its change.
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "inbox mail";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    crate::mail::inbox_mail::send_due(&app).await;
}
