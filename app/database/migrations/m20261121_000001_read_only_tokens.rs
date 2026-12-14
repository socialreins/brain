use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// `api_tokens.read_only`: the token may only read (GET and HEAD on `/v1`, read-only `/mcp`
// tools). Existing tokens keep writing.
const UP: &str = "ALTER TABLE api_tokens ADD COLUMN read_only boolean NOT NULL DEFAULT false;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
