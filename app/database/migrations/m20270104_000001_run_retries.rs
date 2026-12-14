use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// How often a run was tried again after the platform refused a send for rate limiting (nothing
// was sent, so trying again is safe), by itself or by a person.
// `retry_paid`: the step it will send again already took its hit of the team's daily cap.
const UP: &str = "ALTER TABLE automation_runs ADD COLUMN retries integer NOT NULL DEFAULT 0,
  ADD COLUMN retry_paid boolean NOT NULL DEFAULT false;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
