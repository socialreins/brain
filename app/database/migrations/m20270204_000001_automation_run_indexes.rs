use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Two reads scanned every team's runs: whether a DM already answered a waiting flow (once for
// each DM), and the run counts of a team's automations. See `m20270202_000001_delete_tasks_index`.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE INDEX automation_runs_reply_item_idx ON automation_runs (reply_item_id)
    WHERE reply_item_id IS NOT NULL;
CREATE INDEX automation_runs_team_idx ON automation_runs (team_id);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
