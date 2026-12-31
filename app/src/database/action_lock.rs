//! One action on an inbox item at a time, over every process, with no connection held while the
//! network answers: a row in `inbox_action_locks` says who is at it and until when. The holder
//! deletes the row once the action is done and logged; one a dead process left is free after
//! `HOLD_SECS`.
use uuid::Uuid;

use super::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};

/// Longer than an action can take (X: a token renewal, 30 s, and two calls of up to 120 s each)
/// and shorter than the 15 minutes after which an automation run counts as interrupted.
const HOLD_SECS: i32 = 600;

/// The right to act on an item. `release` it when the action is logged; dropped before that (the
/// request was cut off), it is released in the background.
pub struct ActionLock {
    db: DatabaseConnection,
    item: Uuid,
    holder: Uuid,
    held: bool,
}

/// Takes the lock on `action` of `item` (no action: one lock for all of them); `None` while
/// another holds it.
pub async fn take(
    db: &DatabaseConnection,
    item: Uuid,
    action: Option<&str>,
) -> Result<Option<ActionLock>, DbErr> {
    let holder = Uuid::now_v7();
    let key = action.map_or_else(|| item.to_string(), |a| format!("{item}:{a}"));
    // The advisory lock is the one a process from before this table holds during its call, so
    // the two keep apart while a deploy replaces one with the other.
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO inbox_action_locks AS l (inbox_item_id, action, holder, until) \
         SELECT $1, $2, $3, now() + make_interval(secs => $4) \
         WHERE pg_try_advisory_xact_lock(hashtextextended($5, 2)) \
         ON CONFLICT (inbox_item_id, action) DO UPDATE \
         SET holder = excluded.holder, until = excluded.until WHERE l.until < now() \
         RETURNING 1 AS n",
        [
            item.into(),
            action.unwrap_or("any").into(),
            holder.into(),
            f64::from(HOLD_SECS).into(),
            key.into(),
        ],
    );
    let taken = db.query_one_raw(stmt).await?.is_some();
    Ok(taken.then(|| ActionLock {
        db: db.clone(),
        item,
        holder,
        held: true,
    }))
}

impl ActionLock {
    pub async fn release(mut self) {
        self.held = false;
        free(&self.db, self.item, self.holder).await;
    }
}

impl Drop for ActionLock {
    fn drop(&mut self) {
        // With no runtime left the process is ending: the row runs out by itself.
        if self.held && tokio::runtime::Handle::try_current().is_ok() {
            let (db, item, holder) = (self.db.clone(), self.item, self.holder);
            crate::http::task::spawn(async move { free(&db, item, holder).await });
        }
    }
}

/// Only the holder's own row: one that ran out may be someone else's by now.
async fn free(db: &DatabaseConnection, item: Uuid, holder: Uuid) {
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM inbox_action_locks WHERE inbox_item_id = $1 AND holder = $2",
        [item.into(), holder.into()],
    );
    if let Err(e) = db.execute_raw(stmt).await {
        tracing::warn!(error = %e, "inbox action lock not released, it runs out by itself");
    }
}
