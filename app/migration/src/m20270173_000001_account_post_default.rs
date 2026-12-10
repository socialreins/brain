use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The composer ticks an account for a new post only when this is on. Every account starts on, so
// nothing changes until an owner or admin turns one off (`PUT /v1/connections/{id}/default`).
const UP: &str =
    "ALTER TABLE social_accounts ADD COLUMN post_by_default boolean NOT NULL DEFAULT true;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE social_accounts DROP COLUMN IF EXISTS post_by_default;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
