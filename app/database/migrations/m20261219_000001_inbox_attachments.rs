use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// `attachments`: the photos, videos, stickers and links an inbox item carries, as
// [{kind, url, preview_url?}] with https links only (`inbox::Attachment`). Older items have none.
const UP: &str = "ALTER TABLE inbox_items ADD COLUMN attachments jsonb NOT NULL DEFAULT '[]'";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
