use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The set that holds every account is now named "All sets". Only a default set still named exactly
// "Default" is renamed: one a user renamed keeps its name, and so does a team that already has
// another live set named "All sets" (live names are unique per team in any case).
use crate::database::backfills::all_sets_name::UP;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
