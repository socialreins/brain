use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Deleting a contact clears it on the broadcasts it was sent, and the unique index starts with the
// broadcast. See `m20270202_000001_delete_tasks_index`.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE INDEX broadcast_recipients_contact_idx ON broadcast_recipients (contact_id)
    WHERE contact_id IS NOT NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
