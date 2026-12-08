use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The reply queue (decision 0039 in ArchBoss): a reply typed in the web app is saved here and
// answered at once, then sent in the background, so a slow network (a Threads reply waits about
// 30 seconds) no longer ends in "this may have been sent".
//
// `state` is `queued`, `sending`, then `sent`, `failed` (nothing went out: `status`, `error`
// and `message` say why, as the reply route would have) or `unsure` (the send was cut off, so
// the reply may be up). `input` is the reply as asked (text, pictures, suggestion). One active
// job an item at a time: the partial unique index is the lock that makes a double click a
// `409 reply_in_progress`. Additive: the brain before this one never reads the table.
const UP: &str = "CREATE TABLE IF NOT EXISTS reply_jobs (
    id uuid PRIMARY KEY,
    team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
    inbox_item_id uuid NOT NULL REFERENCES inbox_items (id) ON DELETE CASCADE,
    user_id uuid REFERENCES users (id) ON DELETE SET NULL,
    input jsonb NOT NULL,
    state text NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued', 'sending', 'sent', 'failed', 'unsure')),
    status integer,
    error text,
    message text,
    created_at timestamptz NOT NULL DEFAULT now(),
    started_at timestamptz,
    finished_at timestamptz
);
CREATE UNIQUE INDEX IF NOT EXISTS reply_jobs_active ON reply_jobs (inbox_item_id)
    WHERE state IN ('queued', 'sending');
CREATE INDEX IF NOT EXISTS reply_jobs_team_idx ON reply_jobs (team_id, created_at DESC);
CREATE INDEX IF NOT EXISTS reply_jobs_user_idx ON reply_jobs (user_id) WHERE user_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS reply_jobs_finished_idx ON reply_jobs (finished_at)
    WHERE finished_at IS NOT NULL;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS reply_jobs;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
