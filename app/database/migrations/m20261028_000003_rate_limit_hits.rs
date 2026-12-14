use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// One row per counted action, for daily caps that must survive restarts and deletes of what
// they count (e.g. invitations per recipient). Rows older than a day are swept on use.
const UP: &str = r#"CREATE TABLE rate_limit_hits (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  bucket text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX rate_limit_hits_bucket_idx ON rate_limit_hits (bucket, created_at);
CREATE INDEX rate_limit_hits_created_at_idx ON rate_limit_hits (created_at);"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
