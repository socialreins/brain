use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Where a round of an account's inbox read stopped when its time ran out or it hit a cap, so
// the next tick carries on: `notifications_cursor` is the page to read next and
// `notifications_pending_at` the newest item that round saw (it becomes `notifications_seen_at`
// once the round reaches the end); `messages_resume_at` is the last time of the newest
// conversation read so far (conversations are read oldest first).
const UP: &str = "ALTER TABLE social_accounts
  ADD COLUMN notifications_cursor text,
  ADD COLUMN notifications_pending_at timestamptz,
  ADD COLUMN messages_resume_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
