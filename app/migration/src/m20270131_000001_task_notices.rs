use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The mail a task assignment sends (`task_mail`): one row per assignment, queued in the save's
// own transaction and mailed in the background. Posts' notices (`post_notices`) are keyed by
// post, so tasks keep their own table; the operator digest reads only `post_notices` and never
// counts these. `assignee_id` is the person told, `assigned_by` who gave it (null for a token).
// A deleted task takes its unsent notice with it, so nothing is mailed about it.
const UP: &str = "CREATE TABLE task_notices (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    task_id uuid NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    team_id uuid NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    assignee_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    assigned_by uuid REFERENCES users(id) ON DELETE SET NULL,
    kind text NOT NULL CHECK (kind IN ('assigned')),
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz,
    tries int NOT NULL DEFAULT 0,
    retry_at timestamptz
);
CREATE INDEX task_notices_unsent ON task_notices (created_at) WHERE sent_at IS NULL;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS task_notices;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
