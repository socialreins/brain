use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Live set names are unique per team in any case; deleted sets do not hold their name.
const UP: &str = "CREATE UNIQUE INDEX social_sets_live_name_idx \
                  ON social_sets (team_id, lower(name)) WHERE deleted_at IS NULL";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
