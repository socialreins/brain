use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A file the web app sends in parts (`http/handlers/uploads.rs`): when its last part came, so one
// that was left can go. NULL for an upload sent whole.
const UP: &str = "SET LOCAL lock_timeout = '10s';
ALTER TABLE media_uploads ADD COLUMN parts_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
