use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// UTM tags on a post's links (`socialreins_core::utm`): a team's template and a post's own, both
// null for none. Additive, so the old brain keeps running while the new one boots. A plain
// nullable column is a catalog change only: a CHECK would scan `posts` under a lock, and the
// code reads a value that is not an object as none anyway (`Template::stored`).
const UP: &str = "ALTER TABLE teams ADD COLUMN utm jsonb; \
    ALTER TABLE posts ADD COLUMN utm jsonb;";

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
