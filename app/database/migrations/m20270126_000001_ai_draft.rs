use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The reply an `ai_draft_reply` automation action wrote and held for a member to review: a
// public reply is sent only by a person (the reply route clears it), or is discarded.
const UP: &str = "ALTER TABLE inbox_items ADD COLUMN ai_draft text;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
