use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// YouTube posts no longer repeat: a rule already set stops, and the post itself stays as it is.
const UP: &str = "UPDATE posts SET repeat = NULL \
    WHERE platform = 'youtube' AND status IN ('draft', 'scheduled') AND repeat IS NOT NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
