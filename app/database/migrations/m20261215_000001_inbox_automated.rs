use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// `automated_at`: when automations last ran over an inbox item to the end. A new item has none
// until then, so the inbox tick's sweep runs automations again on recent items a crash, a
// restart or a database error left behind (runs are unique per automation and item, so nothing
// sends twice). Items already stored count as done.
const UP: &str = r#"
ALTER TABLE inbox_items ADD COLUMN automated_at timestamptz;
UPDATE inbox_items SET automated_at = now();
CREATE INDEX inbox_items_unautomated_idx ON inbox_items (created_at) WHERE automated_at IS NULL;"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
