use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Deleting an inbox item deletes its assignment notices. See `m20270202_000001_delete_tasks_index`.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE INDEX inbox_notices_item_idx ON inbox_notices (item_id);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
