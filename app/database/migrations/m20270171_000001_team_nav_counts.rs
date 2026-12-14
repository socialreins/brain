use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The sidebar shows how many comments wait on the Comments entry. It is on for every team, and an
// owner or admin can switch it off in the team's settings (`PATCH /v1/team`, `nav_counts`).
const UP: &str = "ALTER TABLE teams ADD COLUMN nav_counts boolean NOT NULL DEFAULT true;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
