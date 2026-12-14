use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When `threads_inbox` last started reading a Threads account's replies and mentions (null: never,
// which is how a new connection is picked up and read for the first time), and when it last read
// the whole 7 days instead of only the recent posts.
const UP: &str = "ALTER TABLE social_accounts ADD COLUMN threads_synced_at timestamptz, \
ADD COLUMN threads_full_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
