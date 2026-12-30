use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Deleting an inbox item or a contact clears it on their testimonials, and
// `testimonials_one_per_item` starts with the team. See `m20270202_000001_delete_tasks_index`.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE INDEX testimonials_inbox_item_idx ON testimonials (inbox_item_id)
    WHERE inbox_item_id IS NOT NULL;
CREATE INDEX testimonials_contact_idx ON testimonials (contact_id) WHERE contact_id IS NOT NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
