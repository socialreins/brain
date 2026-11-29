use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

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

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DELETE FROM post_notices \
                   WHERE kind IN ('awaiting_approval', 'approved', 'rejected');
ALTER TABLE post_notices DROP COLUMN IF EXISTS note, DROP COLUMN IF EXISTS decided_by;
ALTER TABLE post_notices DROP CONSTRAINT post_notices_kind_check;
ALTER TABLE post_notices ADD CONSTRAINT post_notices_kind_check
  CHECK (kind IN ('failed', 'partial', 'late', 'repeat_ended'));";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
