//! The publish round: due posts go out, at each post's time and on every whole minute
//! (`publish::next_round`). A restart first releases the posts a killed process claimed and never
//! started.
use std::time::Duration;

use crate::console::schedule::{every_or_at, in_scope};
use crate::services::publish;
use crate::state::AppState;

use super::MINUTE;

pub const NAME: &str = "publish";

/// Starts the loop at once, in its own task.
pub fn start(app: &AppState) {
    let publish_app = app.clone();
    tokio::spawn(async move {
        // Posts a killed process claimed and never started go out at the first round. Its own
        // task: a panic here must not keep the publish loop from starting.
        let release = publish_app.clone();
        let released = tokio::spawn(async move { publish::release_unstarted(&release.db).await });
        match released.await {
            Ok(Ok(0)) => {}
            Ok(Ok(n)) => tracing::info!(posts = n, "released posts claimed and not started"),
            Ok(Err(e)) => tracing::warn!(error = %e, "releasing unstarted posts failed"),
            Err(e) => tracing::error!(error = %e, "releasing unstarted posts panicked"),
        }
        every_or_at(
            "publish",
            (Duration::ZERO, MINUTE),
            publish_app,
            in_scope(|app| async move {
                // Before `begin`, so the round already judges lateness without our own downtime.
                if let Err(e) = publish::note_tick(&app.db).await {
                    tracing::warn!(error = %e, "publish tick not recorded");
                }
                // Read before `begin`, so no post falls between the two. Without it the next
                // round is a minute away.
                let next = publish::next_round(&app.db).await;
                if let Err(e) = &next {
                    tracing::warn!(error = %e, "the next publish round's time not read");
                }
                // `begin` starts the posts as tasks and returns: a post that takes many minutes
                // does not delay the next round.
                if let Err(e) = publish::begin(&app).await {
                    tracing::warn!(error = %e, "publish tick failed");
                }
                next.ok()
            }),
        )
        .await
    });
}
