use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A flow run parked at a `wait_for_reply` step: `awaiting_reply` until the person's next DM
// (`reply_item_id`, set when it comes, which also brings `resume_at` forward) or the timeout.
// No foreign key on the reply: a run whose answer is gone ends `reply_gone` instead of losing it.
const UP: &str = "ALTER TABLE automation_runs
  ADD COLUMN awaiting_reply boolean NOT NULL DEFAULT false,
  ADD COLUMN reply_item_id uuid;
CREATE INDEX automation_runs_awaiting_reply ON automation_runs (team_id)
  WHERE awaiting_reply AND status = 'waiting';";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
