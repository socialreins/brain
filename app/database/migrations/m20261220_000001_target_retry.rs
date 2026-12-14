use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// One automatic retry (decision 0008, Harun 2026-11-23): a target whose publish failed with an
// error that certainly sent nothing (`connectors::UNSENT`) goes back to `pending` once, with
// `retry_at` about 5 minutes on. `retried` records that it was.
const UP: &str = "ALTER TABLE post_targets ADD COLUMN retry_at timestamptz, \
                  ADD COLUMN retried boolean NOT NULL DEFAULT false;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
