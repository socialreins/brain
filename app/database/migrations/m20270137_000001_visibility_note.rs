use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// What a network did when it kept a published post more private than the post asked (YouTube
// keeps uploads private until Google audits the API project, TikTok posts only to "only me" until
// it reviews the app), shown on the post. Add-only, so the old brain runs beside it in a deploy.
const UP: &str = "ALTER TABLE post_targets ADD COLUMN visibility_note text";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
