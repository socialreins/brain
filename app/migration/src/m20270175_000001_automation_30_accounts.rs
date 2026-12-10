use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Scheduler and Automation takes 30 connected accounts, not 25 (decision 0043, approved by Harun
// 2026-12-10): the references give 30 at the same price. Only a limit moves; no team loses anything.
const UP: &str = "UPDATE plans SET max_accounts = 30 WHERE id = 'automation' AND max_accounts = 25";
const DOWN: &str =
    "UPDATE plans SET max_accounts = 25 WHERE id = 'automation' AND max_accounts = 30";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared(DOWN)
            .await
            .map(|_| ())
    }
}
