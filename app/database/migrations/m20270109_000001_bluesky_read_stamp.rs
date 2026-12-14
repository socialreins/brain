use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When the inbox tick last claimed a Bluesky account for a read: the tick takes the accounts read
// longest ago first and stamps them, so the round no longer needs a lock that holds a database
// connection while every account is read. Null means never (a new connection goes first).
const UP: &str = "ALTER TABLE social_accounts ADD COLUMN inbox_read_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
