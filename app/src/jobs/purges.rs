//! The purges the daily and hourly rounds run: deleted sets, old keys, expired sign-ins and old
//! inbox items. Each statement runs under an advisory lock, so of several instances one deletes
//! and the others skip the round.
use crate::database::{
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement, TransactionTrait,
};
use crate::http::handlers::idempotency;

/// How long a deleted social set can be restored before the purge removes it.
pub const RESTORE_DAYS: i64 = 30;

/// Advisory lock key held by the instance that purges.
const PURGE_LOCK: i64 = 0x0050_5552_4745_5345;

/// Hard-deletes social sets deleted more than `RESTORE_DAYS` ago; their account links go by
/// cascade. Idempotent. Skips (returns 0) while another instance holds the lock.
pub async fn purge_deleted_sets(db: &DatabaseConnection) -> Result<u64, DbErr> {
    let sql = format!(
        "DELETE FROM social_sets WHERE deleted_at < now() - interval '{RESTORE_DAYS} days'"
    );
    purge(db, &sql).await
}

/// Deletes idempotency keys past their 30 days, like `purge_deleted_sets`.
pub async fn purge_idempotency_keys(db: &DatabaseConnection) -> Result<u64, DbErr> {
    purge(db, &idempotency::purge_sql()).await
}

/// Advisory lock key of the session and sign-in link purge, apart from `PURGE_LOCK` so the two
/// jobs, both run at boot, do not make each other skip a round (the next is a day away).
const AUTH_PURGE_LOCK: i64 = 0x0041_5554_4850_5547;

/// Rows deleted per statement by the daily session and sign-in link purge.
pub const AUTH_BATCH: i64 = 1000;

/// How long an expired session or sign-in link stays before the purge removes it.
const AUTH_KEEP_DAYS: i64 = 7;

/// Deletes sessions and sign-in links expired more than `AUTH_KEEP_DAYS` ago, `batch` rows a
/// statement (each in its own short transaction under `AUTH_PURGE_LOCK`) until none are left;
/// returns (sessions, links). Signing in and sending a link already delete expired rows of their
/// table (no grace, unbatched), so this is the backstop for quiet days and the 7-day tail. A
/// used link is deleted when it is opened, so only expired ones remain. Stops early (the rest waits for tomorrow) while another instance holds the lock.
pub async fn purge_expired_auth(db: &DatabaseConnection, batch: i64) -> Result<(u64, u64), DbErr> {
    let mut done = [0, 0];
    for (n, table) in ["sessions", "magic_links"].into_iter().enumerate() {
        let sql = format!(
            "DELETE FROM {table} WHERE token_hash IN (SELECT token_hash FROM {table} \
             WHERE expires_at < now() - interval '{AUTH_KEEP_DAYS} days' LIMIT {batch})"
        );
        loop {
            let rows = purge_locked(db, AUTH_PURGE_LOCK, &sql).await?;
            done[n] += rows;
            if rows < batch as u64 {
                break;
            }
        }
    }
    Ok((done[0], done[1]))
}

/// Runs `sql` under the purge lock; 0 while another instance holds it.
pub(crate) async fn purge(db: &DatabaseConnection, sql: &str) -> Result<u64, DbErr> {
    purge_locked(db, PURGE_LOCK, sql).await
}

/// Runs `sql` under the advisory lock `key`; 0 while another instance holds it.
async fn purge_locked(db: &DatabaseConnection, key: i64, sql: &str) -> Result<u64, DbErr> {
    let txn = db.begin().await?;
    let lock = format!("SELECT pg_try_advisory_xact_lock({key}) AS ok");
    let row = txn
        .query_one_raw(Statement::from_string(DbBackend::Postgres, lock))
        .await?;
    let locked: bool = match row {
        Some(r) => r.try_get("", "ok")?,
        None => false,
    };
    if !locked {
        return Ok(0);
    }
    let done = txn.execute_unprepared(sql).await?;
    txn.commit().await?;
    Ok(done.rows_affected())
}

/// Advisory lock key of the daily inbox retention purge, apart from the others. Public so a test
/// can hold it and prove a second instance skips the round.
pub const INBOX_RETENTION_LOCK: i64 = 0x0049_4e42_5254_4e54;

/// Rows deleted per statement by the daily inbox retention purge.
pub const INBOX_RETENTION_BATCH: i64 = 1000;

/// Deletes inbox items created more than `days` ago, `batch` rows a statement, each in its own
/// short transaction under `INBOX_RETENTION_LOCK`, so a large delete never holds a long one and
/// two instances never delete the same batch; returns how many went. A run that finds the lock
/// held stops early and the other instance carries on. Their replies (`inbox_replies`),
/// automation runs and automation misses go by cascade. Only the items and what belongs to
/// them: contacts, their tags, posts and media stay, and the inbox counts are read from the
/// items that remain. `days` of 0 keeps every item and returns 0.
pub async fn purge_old_inbox_items(
    db: &DatabaseConnection,
    days: i64,
    batch: i64,
) -> Result<u64, DbErr> {
    if days <= 0 || batch <= 0 {
        return Ok(0);
    }
    // `days` and `batch` are a config number and a constant, never text from a request.
    let sql = format!(
        "DELETE FROM inbox_items WHERE id IN (SELECT id FROM inbox_items \
         WHERE created_at < now() - make_interval(days => {days}) \
         ORDER BY created_at LIMIT {batch})"
    );
    let mut done = 0;
    loop {
        let rows = purge_locked(db, INBOX_RETENTION_LOCK, &sql).await?;
        done += rows;
        if rows < batch as u64 {
            break;
        }
    }
    Ok(done)
}
