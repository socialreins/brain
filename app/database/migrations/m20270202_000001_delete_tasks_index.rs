use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Deleting a row makes Postgres look for the rows that point at it. Without an index on the
// pointing column that reads the whole table, once per deleted row, so disconnecting an account
// with 15,000 inbox items read `tasks` 15,000 times inside the request. This and the other
// `m20270202` migrations index the columns that point at rows deleted by the thousand: inbox
// items, contacts and post targets.
// One table a migration, so one transaction a table: a disconnect that is running while this boots
// holds locks on several of these tables, and one transaction over all of them deadlocks with it.
// Each build blocks writes to its table, not reads; `lock_timeout` as in
// `m20270111_000001_scaling_indexes`, which also says why not `CONCURRENTLY`.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE INDEX tasks_inbox_item_idx ON tasks (inbox_item_id) WHERE inbox_item_id IS NOT NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
