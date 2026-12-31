//! One action on an inbox item at a time, over every process, with no connection held while the
//! network answers: a row in `inbox_action_locks` says who is at it and until when. The holder
//! deletes the row once the action is done and logged; one a dead process left is free after
//! `ACTION_SECS` or `REPLY_SECS`. What can take longer runs in `during`, which moves the end on.
use std::{future::Future, time::Duration};

use uuid::Uuid;

use super::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};

/// Longer than an action goes without asking the database (120 s, one call to X), so a database
/// that stops answering in the middle cannot free the item while the call goes on.
const ACTION_SECS: i32 = 180;
/// A reply can be five such calls with no word from the database between them, and a second one is
/// a second message: long, and shorter than the 15 minutes after which an automation run counts
/// as interrupted.
const REPLY_SECS: i32 = 600;
/// How often `during` moves the end on.
const RENEW_EVERY: Duration = Duration::from_secs(20);

/// The right to act on an item. `release` it when the action is logged; dropped before that (the
/// request was cut off), its time ends in the background and the next holder sees it was `cut_off`.
pub struct ActionLock {
    db: DatabaseConnection,
    item: Uuid,
    holder: Uuid,
    secs: i32,
    held: bool,
    cut_off: bool,
}

/// Takes the lock on `action` of `item` (no action: one lock for all of them); `None` while
/// another holds it.
pub async fn take(
    db: &DatabaseConnection,
    item: Uuid,
    action: Option<&str>,
) -> Result<Option<ActionLock>, DbErr> {
    let key = action.map_or_else(|| item.to_string(), |a| format!("{item}:{a}"));
    row(db, item, action.unwrap_or("any"), (key, 2), ACTION_SECS).await
}

/// Takes the lock on a person's reply to `item`; `None` while another reply is going out.
pub async fn take_reply(db: &DatabaseConnection, item: Uuid) -> Result<Option<ActionLock>, DbErr> {
    row(db, item, "reply", (item.to_string(), 1), REPLY_SECS).await
}

async fn row(
    db: &DatabaseConnection,
    item: Uuid,
    action: &str,
    (key, seed): (String, i64),
    secs: i32,
) -> Result<Option<ActionLock>, DbErr> {
    let holder = Uuid::now_v7();
    // The advisory lock is the one a process from before this table holds during its call, so
    // the two keep apart while a deploy replaces one with the other.
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO inbox_action_locks AS l (inbox_item_id, action, holder, until) \
         SELECT $1, $2, $3, now() + make_interval(secs => $4) \
         WHERE pg_try_advisory_xact_lock(hashtextextended($5, $6)) \
         ON CONFLICT (inbox_item_id, action) DO UPDATE \
         SET holder = excluded.holder, until = excluded.until WHERE l.until < now() \
         RETURNING l.xmax <> 0 AS taken_over",
        [
            item.into(),
            action.into(),
            holder.into(),
            f64::from(secs).into(),
            key.into(),
            seed.into(),
        ],
    );
    let Some(row) = db.query_one_raw(stmt).await? else {
        return Ok(None);
    };
    Ok(Some(ActionLock {
        db: db.clone(),
        item,
        holder,
        secs,
        held: true,
        // Postgres sets `xmax` on a row the statement updated, not on one it inserted.
        cut_off: row.try_get("", "taken_over")?,
    }))
}

impl ActionLock {
    /// Whether the holder before never let go: it died, or was cut off, and what it did is unknown.
    pub fn cut_off(&self) -> bool {
        self.cut_off
    }

    /// Runs `work`, keeping the lock however long it takes.
    pub async fn during<T>(&self, work: impl Future<Output = T>) -> T {
        self.during_every(RENEW_EVERY, work).await
    }

    /// `during`, moving the end on every `every`.
    pub async fn during_every<T>(&self, every: Duration, work: impl Future<Output = T>) -> T {
        let renew = async {
            loop {
                tokio::time::sleep(every).await;
                ends_in(&self.db, (self.item, self.holder), self.secs).await;
            }
        };
        tokio::select! {
            done = work => done,
            () = renew => unreachable!("it renews until the work is done"),
        }
    }

    pub async fn release(mut self) {
        // Only the holder's own row: one that ran out may be someone else's by now.
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM inbox_action_locks WHERE inbox_item_id = $1 AND holder = $2",
            [self.item.into(), self.holder.into()],
        );
        match self.db.execute_raw(stmt).await {
            Ok(_) => self.held = false,
            // Dropped as held: its time ends as if the action was cut off.
            Err(e) => tracing::warn!(error = %e, "inbox action lock not released"),
        }
    }
}

impl Drop for ActionLock {
    fn drop(&mut self) {
        // With no runtime left the process is ending: the row runs out by itself.
        if self.held && tokio::runtime::Handle::try_current().is_ok() {
            let (db, row) = (self.db.clone(), (self.item, self.holder));
            crate::http::task::spawn(async move { ends_in(&db, row, 0).await });
        }
    }
}

/// Moves the end of the holder's own row to `secs` from now.
async fn ends_in(db: &DatabaseConnection, (item, holder): (Uuid, Uuid), secs: i32) {
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE inbox_action_locks SET until = now() + make_interval(secs => $3) \
         WHERE inbox_item_id = $1 AND holder = $2",
        [item.into(), holder.into(), f64::from(secs).into()],
    );
    if let Err(e) = db.execute_raw(stmt).await {
        tracing::warn!(error = %e, "inbox action lock keeps its old end");
    }
}
