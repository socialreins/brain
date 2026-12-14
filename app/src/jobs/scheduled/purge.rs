//! The `purge` round of the scheduler.
use std::time::Duration;

use crate::state::AppState;

use crate::services::media;

use crate::services::webhooks;

use crate::jobs::purges::{purge, purge_deleted_sets, purge_idempotency_keys};

pub const NAME: &str = "purge";
pub const PERIOD: Duration = Duration::from_secs(3600);

pub async fn handle(app: AppState) {
    match purge_deleted_sets(&app.db).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(sets = n, "purged deleted social sets"),
        Err(e) => tracing::warn!(error = %e, "social set purge failed"),
    }
    match purge_idempotency_keys(&app.db).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(keys = n, "purged old idempotency keys"),
        Err(e) => tracing::warn!(error = %e, "idempotency key purge failed"),
    }
    match purge(&app.db, &webhooks::purge_sql()).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(deliveries = n, "purged old webhook deliveries"),
        Err(e) => tracing::warn!(error = %e, "webhook delivery purge failed"),
    }
    match purge(&app.db, &webhooks::purge_chat_sql()).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(deliveries = n, "purged old chat deliveries"),
        Err(e) => tracing::warn!(error = %e, "chat delivery purge failed"),
    }
    match media::sweep(&app).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(files = n, "deleted stored media"),
        Err(e) => tracing::warn!(error = %e, "stored media sweep failed"),
    }
}
