//! A year of inbox history by default; `INBOX_RETENTION_DAYS=0` keeps every item.
use std::time::Duration;

use crate::state::AppState;

use crate::jobs::purges::{purge_old_inbox_items, INBOX_RETENTION_BATCH};

pub const NAME: &str = "inbox retention";
pub const PERIOD: Duration = Duration::from_secs(24 * 3600);

pub async fn handle(app: AppState) {
    let days = app
        .settings
        .inbox_retention_days(app.site.inbox_retention_days);
    match purge_old_inbox_items(&app.db, days, INBOX_RETENTION_BATCH).await {
        Ok(0) => {}
        Ok(items) => tracing::info!(items, days, "purged old inbox items"),
        Err(e) => tracing::warn!(error = %e, "inbox retention purge failed"),
    }
}
