use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// YouTube per-post settings (`posts.youtube`, null for none): the visibility the user chose.
// Null or no `privacy` uploads as private.
const UP: &str = "ALTER TABLE posts ADD COLUMN youtube jsonb;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
