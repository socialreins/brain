use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Every page of the inbox asks when each person last wrote to a Meta account (the reply window,
// `last_messages` in `http/handlers/inbox.rs`). Without this index that reads all messages of the
// account: 38 ms a page with 120,000 items under load, more than half of the database's work.
// Additive: an index only.
const UP: &str = "CREATE INDEX IF NOT EXISTS inbox_items_dm_author_idx ON inbox_items
    (social_account_id, author_id, received_at DESC) WHERE kind = 'dm';";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
