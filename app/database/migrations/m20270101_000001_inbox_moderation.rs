use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// What a person did to a Facebook or Instagram comment from the inbox: `{hidden, liked, deleted}`,
// only the keys that were set. Meta's webhook does not say, so this is what SocialReins did.
const UP: &str = "ALTER TABLE inbox_items ADD COLUMN moderation jsonb NOT NULL DEFAULT '{}';";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
