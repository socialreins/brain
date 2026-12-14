use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Automation flows. An automation holds `actions` or, in `steps`, an ordered list of sends and
// waits. A run of a flow keeps the step it last tried (`step_index`), the md5 of the steps it
// started on (`steps_hash`, so it never goes on with other steps) and, while it waits
// (`status = 'waiting'`), when it goes on (`resume_at`). A Meta quick reply click is a `dm`
// item with the button's payload, which runs `button_clicked` automations.
const UP: &str = "ALTER TABLE automations ADD COLUMN steps jsonb,
  DROP CONSTRAINT automations_trigger_check,
  ADD CONSTRAINT automations_trigger_check CHECK (trigger IN ('button_clicked',
    'comment_received', 'dm_received', 'mention_received', 'new_follower', 'story_reply'));
ALTER TABLE automation_runs ADD COLUMN step_index integer,
  ADD COLUMN resume_at timestamptz,
  ADD COLUMN steps_hash text,
  DROP CONSTRAINT automation_runs_status_check,
  ADD CONSTRAINT automation_runs_status_check
    CHECK (status IN ('running', 'waiting', 'sent', 'failed', 'skipped'));
CREATE INDEX automation_runs_waiting_idx ON automation_runs (resume_at)
  WHERE status = 'waiting';
ALTER TABLE inbox_items ADD COLUMN button_payload text;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
