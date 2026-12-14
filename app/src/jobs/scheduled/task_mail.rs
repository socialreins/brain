//! Mail about tasks given to someone (`task_mail`), queued by their saves.
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "task mail";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    crate::mail::task_mail::send_due(&app).await;
}
