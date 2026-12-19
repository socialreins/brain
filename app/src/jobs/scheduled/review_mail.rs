//! Mail when a client answers a review link (`review_mail`), queued with the answer.
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "review mail";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    crate::mail::review_mail::send_due(&app).await;
}
