use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A token an AI app got by signing in (`http/handlers/mcp_oauth.rs`) ends after this many days
// without use: each use moves its `expires_at`. Null for a token a person made, and for the ones
// made before this. Additive.
const UP: &str = "ALTER TABLE api_tokens ADD COLUMN IF NOT EXISTS idle_days integer;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
