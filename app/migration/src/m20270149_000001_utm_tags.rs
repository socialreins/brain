use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// UTM tags on a post's links (`socialreins_core::utm`): a team's template and a post's own, both
// null for none. Additive, so the old brain keeps running while the new one boots.
const UP: &str = "ALTER TABLE teams ADD COLUMN utm jsonb \
    CHECK (utm IS NULL OR jsonb_typeof(utm) = 'object'); \
    ALTER TABLE posts ADD COLUMN utm jsonb \
    CHECK (utm IS NULL OR jsonb_typeof(utm) = 'object');";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE posts DROP COLUMN IF EXISTS utm; \
                   ALTER TABLE teams DROP COLUMN IF EXISTS utm;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
