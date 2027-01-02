use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// More than one automatic retry: `retries` counts how many a target has had, so the next wait
// is longer than the last. A target already waiting has had its first.
const UP: &str = "ALTER TABLE post_targets ADD COLUMN retries smallint NOT NULL DEFAULT 0; \
                  UPDATE post_targets SET retries = 1 WHERE retried AND status = 'pending';";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
