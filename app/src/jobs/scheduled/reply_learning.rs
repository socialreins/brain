//! The learning run for AI replies, for the teams whose schedule is due (`reply_learning`).
use std::time::Duration;

use crate::state::AppState;

pub const NAME: &str = "reply learning";
pub const PERIOD: Duration = Duration::from_secs(crate::http::handlers::reply_learning::EVERY_SECS);

pub async fn handle(app: AppState) {
    if let Err(e) = crate::http::handlers::reply_learning::tick(&app).await {
        tracing::warn!(error = %e, "reply learning tick failed");
    }
}
