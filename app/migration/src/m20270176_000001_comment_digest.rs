use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// How often a team hears of the comments and mentions still waiting (`inbox_mail::digest`): `off`,
// `daily` (what every team got until now) or `weekly`, which is the default for every team, old
// and new. A weekly digest looks back 7 days and is queued at most once in 7 days, so a row says
// how many days it covers (`inbox_digests.days`). An owner or admin changes it in the team's
// settings (`PATCH /v1/team`, `comment_digest`) and the welcome page offers it to a new team.
const UP: &str = "ALTER TABLE teams ADD COLUMN comment_digest text NOT NULL DEFAULT 'weekly'
    CHECK (comment_digest IN ('off', 'daily', 'weekly'));
ALTER TABLE inbox_digests ADD COLUMN days int NOT NULL DEFAULT 1;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE inbox_digests DROP COLUMN IF EXISTS days;
ALTER TABLE teams DROP COLUMN IF EXISTS comment_digest;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
