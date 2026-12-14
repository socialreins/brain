use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// An optional name for a waitlist signup, set after joining with a token the join
// answered (only its SHA-256 hex is stored). Existing rows keep `verified_at` as it is: it is
// only ever set by opening the emailed link, so nobody becomes verified by this migration.
const UP: &str = "ALTER TABLE waitlist_signups ADD COLUMN name text,
  ADD COLUMN name_token_hash text UNIQUE;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
