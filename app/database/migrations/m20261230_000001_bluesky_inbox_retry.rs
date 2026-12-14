use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When a rate-limited inbox read may be tried again: the tick leaves the account alone until
// then, so a 429 is not hit every minute.
const UP: &str = "ALTER TABLE social_accounts ADD COLUMN inbox_retry_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
