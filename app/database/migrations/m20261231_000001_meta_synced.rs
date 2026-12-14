use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When `meta_inbox::backfill` last started reading a Facebook or Instagram account's recent
// comments and conversations; null means never, which is how a new connection is picked up.
const UP: &str = "ALTER TABLE social_accounts ADD COLUMN meta_synced_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
