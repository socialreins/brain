//! The `meta backfill` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::meta_inbox;

use super::MINUTE;

pub const NAME: &str = "meta backfill";
pub const PERIOD: Duration = MINUTE;

/// Starts what reads a new account right after its connect, beside the rounds.
pub fn start_first_reads(app: &AppState) {
    let read = crate::console::schedule::in_scope(meta_inbox::read_connected);
    crate::http::task::spawn(read(app.clone()));
}

pub async fn handle(app: AppState) {
    if let Err(e) = meta_inbox::tick(&app).await {
        tracing::warn!(error = %e, "meta backfill tick failed");
    }
}
