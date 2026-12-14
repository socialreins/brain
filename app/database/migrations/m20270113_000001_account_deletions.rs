use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// One row per account a person deleted themselves (decision 0019). Counts only: no user id,
// email or team id, so the row is no personal data and outlives everything it describes.
const UP: &str = r#"CREATE TABLE account_deletions (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  deleted_at timestamptz NOT NULL DEFAULT now(),
  teams_deleted integer NOT NULL,
  teams_left integer NOT NULL,
  subscriptions_cancelled integer NOT NULL
)"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
