//! The `auth purge` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::jobs::purges::{purge_expired_auth, AUTH_BATCH};

pub const NAME: &str = "auth purge";
pub const PERIOD: Duration = Duration::from_secs(24 * 3600);

pub async fn handle(app: AppState) {
    match purge_expired_auth(&app.db, AUTH_BATCH).await {
        Ok((0, 0)) => {}
        Ok((sessions, links)) => {
            tracing::info!(sessions, links, "purged expired sessions and sign-in links")
        }
        Err(e) => tracing::warn!(error = %e, "expired session and link purge failed"),
    }
}
