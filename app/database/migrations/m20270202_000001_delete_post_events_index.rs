use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Deleting a post, or putting a late one back to draft, deletes its targets and their events.
// See `m20270202_000001_delete_tasks_index`.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE INDEX post_events_target_idx ON post_events (target_id) WHERE target_id IS NOT NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
