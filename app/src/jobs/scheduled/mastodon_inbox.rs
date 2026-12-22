//! Which Mastodon accounts are due (every 5 minutes) is decided by the account's own stamp
//! (`mastodon_inbox`).
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "mastodon inbox";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::mastodon_inbox::tick(&app).await {
        tracing::warn!(error = %e, "mastodon inbox tick failed");
    }
}
