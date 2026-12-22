use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// X posts read for their stats in a UTC month (its first day), all accounts together: X bills
// each one, so `metrics` stops at the month's limit. Additive only.
const UP: &str = "CREATE TABLE x_stats_usage (month date PRIMARY KEY, reads bigint NOT NULL);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
