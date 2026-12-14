use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A repeat whose next copy could not be made is mailed about too (`post_mail::Kind::RepeatEnded`).
const UP: &str = "ALTER TABLE post_notices DROP CONSTRAINT post_notices_kind_check;
ALTER TABLE post_notices ADD CONSTRAINT post_notices_kind_check
  CHECK (kind IN ('failed', 'partial', 'late', 'repeat_ended'));";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
