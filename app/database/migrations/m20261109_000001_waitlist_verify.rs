use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Waitlist email confirmation: the emailed link carries a token whose SHA-256 hex is stored in
// verify_token_hash; verify_sent_at throttles resends. Existing rows stay unverified.
const UP: &str = "ALTER TABLE waitlist_signups ADD COLUMN verified_at timestamptz,
  ADD COLUMN verify_token_hash text UNIQUE,
  ADD COLUMN verify_sent_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
