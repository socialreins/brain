use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// What a network did when it kept a published post more private than the post asked (YouTube
// keeps uploads private until Google audits the API project, TikTok posts only to "only me" until
// it reviews the app), shown on the post. Add-only, so the old brain runs beside it in a deploy.
const UP: &str = "ALTER TABLE post_targets ADD COLUMN visibility_note text";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE post_targets DROP COLUMN IF EXISTS visibility_note";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
