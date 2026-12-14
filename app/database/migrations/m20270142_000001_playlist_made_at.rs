use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When a list's playlist was made on the network (or found again after a lost answer). YouTube
// can answer "playlist not found" for a playlist it has only just made, so one made less than
// 30 minutes ago is never taken as deleted (`playlists::gone`). `started_at` is the first
// attempt, which can be long before. Null for the rows there already: they are not new.
const UP: &str = "ALTER TABLE list_playlists ADD COLUMN made_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
