use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Likes and reposts of an account's posts are stored as quiet inbox items (`like`, `repost`),
// `done` from the start like follows, and listed only as activity.
const UP: &str = "ALTER TABLE inbox_items DROP CONSTRAINT inbox_items_kind_check,
  ADD CONSTRAINT inbox_items_kind_check
    CHECK (kind IN ('comment', 'mention', 'dm', 'follow', 'like', 'repost'));";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
