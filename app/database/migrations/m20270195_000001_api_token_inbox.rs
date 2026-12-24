use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Whether a token may read and answer the inbox. Off for every token made before this: people
// gave those access to posts, not to their private messages. Additive.
const UP: &str =
    "ALTER TABLE api_tokens ADD COLUMN IF NOT EXISTS inbox boolean NOT NULL DEFAULT false;
ALTER TABLE oauth_codes ADD COLUMN IF NOT EXISTS inbox boolean NOT NULL DEFAULT false;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
