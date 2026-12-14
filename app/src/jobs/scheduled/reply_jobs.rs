//! Replies queued from the web app: jobs nobody picked up are run, cut-off sends are marked
//! unsure (`reply_jobs`).
use std::time::Duration;

use crate::state::AppState;

pub const NAME: &str = "reply jobs";
pub const PERIOD: Duration = Duration::from_secs(30);

pub async fn handle(app: AppState) {
    if let Err(e) = crate::jobs::reply_jobs::sweep(&app).await {
        tracing::error!(error = %e, "reply job sweep failed");
    }
}
