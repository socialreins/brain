use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Deleting an inbox item deletes its reply jobs, and `reply_jobs_active` holds only the running
// ones. See `m20270202_000001_delete_tasks_index`.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE INDEX reply_jobs_item_idx ON reply_jobs (inbox_item_id);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
