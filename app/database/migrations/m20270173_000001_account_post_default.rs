use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The composer ticks an account for a new post only when this is on. Every account starts on, so
// nothing changes until an owner or admin turns one off (`PUT /v1/connections/{id}/default`).
const UP: &str =
    "ALTER TABLE social_accounts ADD COLUMN post_by_default boolean NOT NULL DEFAULT true;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
