use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A contact can come from a team's spreadsheet (`POST /v1/contacts/import`), which may carry an
// email. It is the team's own record, never used to write to anyone, and no inbox item sets it.
const UP: &str = "ALTER TABLE contacts ADD COLUMN email text;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE contacts DROP COLUMN IF EXISTS email;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
