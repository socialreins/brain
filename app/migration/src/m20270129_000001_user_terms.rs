use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// When a person agreed to the Terms of Service and the Privacy Policy, and which version of them
// (`auth::TERMS_VERSION`). A public sign-up records the agreement before the app opens, and a new
// version of the text asks everyone again. Null on a user who signed up before this.
const UP: &str = "ALTER TABLE users ADD COLUMN terms_accepted_at timestamptz,
    ADD COLUMN terms_version text;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE users DROP COLUMN IF EXISTS terms_accepted_at,
            DROP COLUMN IF EXISTS terms_version;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
