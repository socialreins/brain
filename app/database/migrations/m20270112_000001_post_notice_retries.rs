use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A failure notice whose mail could not be sent (every recipient failed) goes back to unsent
// and is tried again later, up to `post_mail::RETRIES` times: `tries` counts them, `retry_at`
// is when the next one is due.
const UP: &str = "ALTER TABLE post_notices
  ADD COLUMN tries int NOT NULL DEFAULT 0,
  ADD COLUMN retry_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
