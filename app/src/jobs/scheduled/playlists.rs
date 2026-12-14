//! A list's playlists: made and filled after its posts publish (`playlists`).
use std::time::Duration;

use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "playlists";
pub const PERIOD: Duration = MINUTE;

pub async fn handle(app: AppState) {
    if let Err(e) = crate::services::playlists::tick(&app).await {
        tracing::warn!(error = %e, "playlists tick failed");
    }
}
