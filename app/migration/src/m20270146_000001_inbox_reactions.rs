use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A person's reaction to a message on Messenger or Instagram (`message_reactions`). Meta sends
// one event per add or removal, naming the message and the person, never a new item: the row
// hangs off the message already stored and goes with it. One row per person and message, so a
// second emoji replaces the first and a removal deletes it. `reaction` is Meta's own word for it
// (`love`, `like`) and `emoji` the character it sent; a removal names neither and the row is
// deleted. `create table if not exists` because a mixed fleet may run the read before the write.
const UP: &str = "CREATE TABLE IF NOT EXISTS inbox_reactions (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  inbox_item_id uuid NOT NULL REFERENCES inbox_items (id) ON DELETE CASCADE,
  platform text NOT NULL,
  author_id text NOT NULL,
  author_name text,
  author_handle text,
  reaction text NOT NULL DEFAULT '',
  emoji text NOT NULL DEFAULT '',
  reacted_at timestamptz NOT NULL,
  UNIQUE (inbox_item_id, author_id));
CREATE INDEX IF NOT EXISTS inbox_reactions_team_idx ON inbox_reactions (team_id);";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS inbox_reactions;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
