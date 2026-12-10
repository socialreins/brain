use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// AI comment replies may use the odd emoji where it fits, so the replies read lively. On for every
// team (including one that already saved its AI settings): a team switches it off with
// `features.comment_replies.emojis` of `PUT /v1/team/ai`.
const UP: &str = "ALTER TABLE team_ai ADD COLUMN emojis boolean NOT NULL DEFAULT true;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE team_ai DROP COLUMN IF EXISTS emojis;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
