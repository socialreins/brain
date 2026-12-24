use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Whether a link in bio page also lists the set's latest published posts. Off for every page
// made before this. Additive.
const UP: &str =
    "ALTER TABLE bio_pages ADD COLUMN IF NOT EXISTS latest_posts boolean NOT NULL DEFAULT false;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
