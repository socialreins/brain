use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The accounts a post goes to (decision 0008, Harun 2026-11-23): a JSON list of social account
// ids of its platform in its set, or null for every one of them, as before.
const UP: &str = "ALTER TABLE posts ADD COLUMN account_ids jsonb";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
