use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Post approvals mail too (`post_mail::Kind::Awaiting`, `Approved` and `Rejected`): owners and
// admins hear about a post waiting for them, and its author hears the decision. A decision
// notice keeps the note and who decided it at the time, so a later decision does not rewrite
// the mail already queued.
const UP: &str = "ALTER TABLE post_notices DROP CONSTRAINT post_notices_kind_check;
ALTER TABLE post_notices ADD CONSTRAINT post_notices_kind_check CHECK (kind IN \
  ('failed', 'partial', 'late', 'repeat_ended', 'awaiting_approval', 'approved', 'rejected'));
ALTER TABLE post_notices
  ADD COLUMN note text,
  ADD COLUMN decided_by uuid REFERENCES users(id) ON DELETE SET NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
