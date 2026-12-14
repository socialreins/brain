//! Which channels are due, and how often, is the channel's own setting (`youtube_inbox`).
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "youtube inbox";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::youtube_inbox::tick(&app).await {
        tracing::warn!(error = %e, "youtube inbox tick failed");
    }
}
