use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// `teams.audience`: the team uses Contacts, Broadcasts and Newsletters, so the web app shows
// them as one Audience item in its sidebar. Off by default; it hides nothing in brain.
const UP: &str = "ALTER TABLE teams ADD COLUMN audience boolean NOT NULL DEFAULT false;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE teams DROP COLUMN IF EXISTS audience;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
