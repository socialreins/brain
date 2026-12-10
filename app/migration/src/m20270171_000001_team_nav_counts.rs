use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The sidebar shows how many comments wait on the Comments entry. It is on for every team, and an
// owner or admin can switch it off in the team's settings (`PATCH /v1/team`, `nav_counts`).
const UP: &str = "ALTER TABLE teams ADD COLUMN nav_counts boolean NOT NULL DEFAULT true;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE teams DROP COLUMN IF EXISTS nav_counts;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
