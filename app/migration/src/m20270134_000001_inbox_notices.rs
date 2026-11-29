use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The mail a comment, mention or DM sends when it is given to someone (`inbox_mail`): one row
// per assignment, queued in the change's own transaction and mailed in the background. Keyed by
// the item, so a change that keeps the same assignee queues nothing new. `assignee_id` is the
// person told, `assigned_by` who gave it (null when nobody is named). A deleted item takes its
// unsent notice with it, so nothing is mailed about it.
const UP: &str = "CREATE TABLE inbox_notices (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    item_id uuid NOT NULL REFERENCES inbox_items(id) ON DELETE CASCADE,
    team_id uuid NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    assignee_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    assigned_by uuid REFERENCES users(id) ON DELETE SET NULL,
    kind text NOT NULL CHECK (kind IN ('assigned')),
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz,
    tries int NOT NULL DEFAULT 0,
    retry_at timestamptz
);
CREATE INDEX inbox_notices_unsent ON inbox_notices (created_at) WHERE sent_at IS NULL;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS inbox_notices;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
