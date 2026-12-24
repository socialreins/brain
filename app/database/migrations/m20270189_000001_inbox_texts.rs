use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The words of a LinkedIn member's comment, which may be kept for two days only
// (`services/linkedin_inbox.rs`). They are here and not in `inbox_items.text` so that the database
// backup can leave them out (`--exclude-table-data`, `ops/backup/backup.sh`): dumps live for weeks.
// `created_at` is the item's. Additive: a new table only.
const UP: &str = "CREATE TABLE IF NOT EXISTS inbox_texts (
    item_id uuid PRIMARY KEY REFERENCES inbox_items (id) ON DELETE CASCADE,
    text text NOT NULL,
    created_at timestamptz NOT NULL
);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
