use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Once, with the change that marks a comment or mention done when it is answered, from here
// (`inbox::send`) or on the network (`inbox::answered_elsewhere`), even when someone wrote under it
// after the reply (that newer comment is its own open item). An open comment or mention that already
// has an answer is done. Repeating it changes nothing.
pub const BACKFILL: &str = "
UPDATE inbox_items SET state = 'done'
WHERE state = 'open' AND kind IN ('comment', 'mention') AND replied_at IS NOT NULL;
";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared(BACKFILL)
            .await
            .map(|_| ())
    }

    // Data only: which items were open before is not kept, so nothing is put back.
    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
