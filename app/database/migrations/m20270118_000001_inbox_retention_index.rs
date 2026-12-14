use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The daily inbox retention purge (`scheduler::purge_old_inbox_items`) deletes items by
// `created_at`; without an index every batch of 1000 scans the table, so the purge costs more
// the more history a team keeps. One transaction like every other migration, so not
// `CONCURRENTLY` (see `m20270111_000001_scaling_indexes`); a few seconds at a million rows, and
// `lock_timeout` fails this boot instead of queueing every writer behind it.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE INDEX inbox_items_created_idx ON inbox_items (created_at);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
