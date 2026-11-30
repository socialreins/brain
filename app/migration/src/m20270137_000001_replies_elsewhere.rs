use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A reply the account wrote on the network itself, outside SocialReins, which the inbox sync
// found under a comment it holds (`inbox::answered_elsewhere`): kept with the comment's replies,
// marked so the reader can say where it was written. It also sets the comment's `replied_at`.
const UP: &str = "ALTER TABLE inbox_replies ADD COLUMN elsewhere boolean NOT NULL DEFAULT false;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE inbox_replies DROP COLUMN IF EXISTS elsewhere;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
