//! Gives back X credits a crash or a failed release left spent on a post that sent nothing.
use std::time::Duration;

use crate::state::AppState;

pub const NAME: &str = "x credit sweep";
pub const PERIOD: Duration = Duration::from_secs(3600);

pub async fn handle(app: AppState) {
    match crate::modules::billing::x_credit_sweep::sweep(&app).await {
        Ok((0, _)) => {}
        Ok((credits, posts)) => {
            tracing::info!(credits, posts, "gave back x credits of posts never sent")
        }
        Err(e) => tracing::warn!(error = %e, "x credit sweep failed"),
    }
}
