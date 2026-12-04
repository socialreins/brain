use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Instagram per-post settings (decision 0033): `{"trial_reel": "MANUAL" | "SS_PERFORMANCE"}`
// publishes the Reel as a trial reel. Additive: a nullable column, null for every existing post
// (a normal post), and the old brain ignores it while it still runs during a deploy.
const UP: &str = "ALTER TABLE posts ADD COLUMN instagram jsonb";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE posts DROP COLUMN IF EXISTS instagram";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
