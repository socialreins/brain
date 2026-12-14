use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Meta items link to where they live (Bluesky's link is built from the item's at:// uri).
const UP: &str = "ALTER TABLE inbox_items ADD COLUMN permalink text";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
