//! What an automation does on Bluesky beside sending a text: like the comment or mention, repost
//! it, follow its author back. Each goes through the same code as the inbox's own buttons
//! (`bluesky_actions::perform`: the same live-state check, the same refusals, and a row in
//! `inbox_actions` with nobody as `done_by`), under the same per-item lock, so an automation and
//! a click, or two automations, never make two records. The caller (`automations::effect`)
//! claims the action first, like a send, and turns what comes back into a result.
use crate::database::{action_lock, ConnectionTrait, DbBackend, Statement};
use serde_json::json;

use crate::{
    models::{Automation, InboxItem, SocialAccount},
    state::AppState,
};

use crate::services::automations::ActionResult;

use crate::services::bluesky_actions::{self, Action, Extra};

use crate::services::connectors::bluesky::InboxError;

fn result(
    kind: &str,
    status: &str,
    reason: Option<&str>,
    remote_id: Option<String>,
) -> ActionResult {
    ActionResult {
        kind: kind.into(),
        status: status.into(),
        reason: reason.map(Into::into),
        remote_id,
        ..Default::default()
    }
}

/// Does `action` (`Like`, `Repost` or `Follow`) on `item` from a Bluesky `account`, once. Never
/// errors: what went wrong is the result, `skipped` when there was nothing to do there (the item
/// is no place for it, Bluesky is busy, the post is gone), `failed` otherwise.
pub async fn bluesky(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    a: &Automation,
    (kind, action): (&str, Action),
) -> ActionResult {
    let skipped = |why: &str| result(kind, "skipped", Some(why), None);
    if account.provider != "bluesky" {
        // Refused before anything is called or logged: it is no Bluesky item.
        return skipped("not_supported");
    }
    let lock = match action_lock::take(&app.db, item.id, Some(action.as_str())).await {
        Ok(Some(lock)) => lock,
        Ok(None) => return skipped("action_in_progress"),
        Err(e) => {
            tracing::error!(error = %e, item = %item.id, "automation action lock");
            return result(kind, "failed", Some("internal"), None);
        }
    };
    // A fan who likes ten posts in a round is followed once: the AppView may not show the first
    // follow yet when the next like is looked at, so our own log is asked too.
    if action == Action::Follow {
        let done = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT 1 AS n FROM inbox_actions WHERE social_account_id = $1 AND action = 'follow' \
             AND target = $2 AND status = 'done' AND created_at > now() - interval '1 day'",
            [account.id.into(), item.author_id.clone().into()],
        );
        if matches!(app.db.query_one_raw(done).await, Ok(Some(_))) {
            lock.release().await;
            return skipped("already_done");
        }
    }
    let outcome = bluesky_actions::perform(app, account, item, action, &Extra::default()).await;
    if outcome == Err(InboxError::Reconnect) {
        crate::jobs::expiry::flag_reconnect(&app.db, account.id).await;
    }
    let detail = json!({ "automation": a.id });
    if let Err(e) = bluesky_actions::log(app, item, None, action, &outcome, detail).await {
        tracing::error!(error = %e, item = %item.id, "automation action not logged");
    }
    lock.release().await;
    match outcome {
        Ok(remote) => result(kind, "done", None, remote),
        Err(e @ (InboxError::Invalid(_) | InboxError::RateLimited | InboxError::PostGone)) => {
            skipped(e.code())
        }
        Err(e) => result(kind, "failed", Some(e.code()), None),
    }
}
