//! X access tokens last two hours.
use std::time::Duration;

use crate::{http::handlers::x, state::AppState};

pub const NAME: &str = "x tokens";
pub const PERIOD: Duration = Duration::from_secs(15 * 60);

pub async fn handle(app: AppState) {
    match x::refresh_tokens(&app).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(accounts = n, "renewed x tokens"),
        Err(e) => tracing::warn!(error = %e, "x token refresh failed"),
    }
}
