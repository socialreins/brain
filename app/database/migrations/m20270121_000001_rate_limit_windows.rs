use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// One row per rate limit bucket (`<prefix>:<key>`), for the short burst limits that used to be
// counted in process memory. `window_start` is when the current window began, `hits` how many
// checks it has counted, so one upsert sees the whole window across every replica. Rows are
// swept a day after their window began (longer than any window uses).
const UP: &str = r#"CREATE TABLE rate_limit_windows (
  bucket text PRIMARY KEY,
  window_start timestamptz NOT NULL,
  hits bigint NOT NULL);
CREATE INDEX rate_limit_windows_start_idx ON rate_limit_windows (window_start);"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
