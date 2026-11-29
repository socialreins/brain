use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The daily task reminder (`task_mail::digest`): one row a person a day, queued once at 08:00 UTC
// and mailed in the background with the same claim and retry path as an assignment notice.
// `UNIQUE (user_id, day)` is what makes a second round the same day send nothing, and what makes
// a person with tasks in two teams get one mail. A row whose day has passed is dropped without a
// mail (`send_digest`), so a retry that crossed midnight cannot describe the wrong day.
const UP: &str = "CREATE TABLE task_digests (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    day date NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz,
    tries int NOT NULL DEFAULT 0,
    retry_at timestamptz,
    UNIQUE (user_id, day)
);
CREATE INDEX task_digests_unsent ON task_digests (created_at) WHERE sent_at IS NULL;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS task_digests;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
