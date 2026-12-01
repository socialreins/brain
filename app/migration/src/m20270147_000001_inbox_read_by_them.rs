use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// When the person on the other side last read a Meta DM conversation (`message_reads`, the
// `read` event's watermark). It sits on the DM items of one conversation, since the item read
// answers one item and must say whether our last reply was seen. A later read moves it forward
// and an older one changes nothing. `if not exists` because a mixed fleet may run the read
// before the write.
const UP: &str = "ALTER TABLE inbox_items ADD COLUMN IF NOT EXISTS read_by_them_at timestamptz;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE inbox_items DROP COLUMN IF EXISTS read_by_them_at;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
