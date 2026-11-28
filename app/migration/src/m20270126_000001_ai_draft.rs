use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The reply an `ai_draft_reply` automation action wrote and held for a member to review: a
// public reply is sent only by a person (the reply route clears it), or is discarded.
const UP: &str = "ALTER TABLE inbox_items ADD COLUMN ai_draft text;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE inbox_items DROP COLUMN IF EXISTS ai_draft;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
