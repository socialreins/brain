use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A queue slot is primary or secondary. `slots` keeps every slot as before; `secondary` lists the
// minutes of the week of the ones that are secondary, so a queue saved before this has only
// primary slots and nothing changes for it.
const UP: &str =
    "ALTER TABLE queue_schedules ADD COLUMN secondary jsonb NOT NULL DEFAULT '[]'::jsonb;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
