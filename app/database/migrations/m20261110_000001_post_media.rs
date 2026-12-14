use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A post's media, downloaded at publish time into brain's storage (local disk or a bucket) and
// deleted once the post settles. No foreign key: a deleted post leaves its rows behind for the
// sweep, which deletes the stored file before the row.
const UP: &str = "CREATE TABLE post_media (
  id uuid PRIMARY KEY,
  post_id uuid NOT NULL,
  source_url text NOT NULL,
  storage_key text NOT NULL,
  content_type text NOT NULL,
  size bigint NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (post_id, source_url)
);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
