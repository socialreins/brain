use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A like (or reaction) a person leaves on a reply we sent answers the comment it answers, when
// the team turns it on (`inbox::liked_reply_answers`). Off for every team there already, so
// nothing changes until a team switches it on. The index looks a liked post up among the replies
// the inbox kept.
const UP: &str = "ALTER TABLE teams ADD COLUMN likes_answer boolean NOT NULL DEFAULT false;
CREATE INDEX inbox_replies_remote_idx ON inbox_replies (remote_id);";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP INDEX IF EXISTS inbox_replies_remote_idx;
ALTER TABLE teams DROP COLUMN IF EXISTS likes_answer;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
