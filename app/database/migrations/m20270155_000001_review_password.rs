use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// An optional password on a client review link. Only its argon2 PHC string is kept; existing
// links stay open without one. Additive: one nullable column, nothing old is touched.
const UP: &str = "ALTER TABLE review_links ADD COLUMN password_hash text;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
