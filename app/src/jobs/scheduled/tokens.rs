//! The `tokens` round of the scheduler.
use std::time::Duration;

use crate::{
    http::handlers::{linkedin, mastodon, pinterest, threads},
    state::AppState,
};

use crate::jobs::expiry;

pub const NAME: &str = "tokens";
pub const PERIOD: Duration = Duration::from_secs(24 * 3600);

pub async fn handle(app: AppState) {
    match threads::refresh_tokens(&app).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(accounts = n, "extended threads tokens"),
        Err(e) => tracing::warn!(error = %e, "threads token refresh failed"),
    }
    match linkedin::refresh_tokens(&app).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(accounts = n, "renewed linkedin tokens"),
        Err(e) => tracing::warn!(error = %e, "linkedin token refresh failed"),
    }
    match pinterest::refresh_tokens(&app).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(accounts = n, "renewed pinterest tokens"),
        Err(e) => tracing::warn!(error = %e, "pinterest token refresh failed"),
    }
    match mastodon::refresh_limits(&app).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(servers = n, "read mastodon server limits"),
        Err(e) => tracing::warn!(error = %e, "mastodon limits refresh failed"),
    }
    match crate::jobs::meta_avatars::refresh(&app).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(pictures = n, "refreshed meta pictures"),
        Err(e) => tracing::warn!(error = %e, "meta picture refresh failed"),
    }
    match expiry::notify(&app).await {
        Ok(0) => {}
        Ok(n) => tracing::info!(accounts = n, "mailed about expiring or refused tokens"),
        Err(e) => tracing::warn!(error = %e, "expiry mail failed"),
    }
}
