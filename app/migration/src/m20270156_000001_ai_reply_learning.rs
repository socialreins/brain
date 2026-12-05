use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// AI reply learning (decision 0034 in ArchBoss). `ai_reply_examples` holds, per team, the
// suggestions shown for an item and, once a person replied, what went out: the team's own
// replies become examples in its next prompts, never another team's. A row goes with its team,
// its account and its item (cascade), so it is kept no longer than the inbox keeps the comment
// (the retention purge and any delete take it along). Rows never answered are pruned by the
// suggestion call. `team_ai.learn` (on by default) and `voice`, a
// short description of the team's replies it can edit. Additive only: the old brain ignores it.
const UP: &str = r#"
ALTER TABLE team_ai ADD COLUMN learn boolean NOT NULL DEFAULT true, ADD COLUMN voice text;
CREATE TABLE ai_reply_examples (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  social_account_id uuid NOT NULL REFERENCES social_accounts (id) ON DELETE CASCADE,
  inbox_item_id uuid NOT NULL UNIQUE REFERENCES inbox_items (id) ON DELETE CASCADE,
  platform text NOT NULL,
  via text NOT NULL CHECK (via IN ('public', 'dm')),
  comment text NOT NULL,
  suggested jsonb NOT NULL DEFAULT '[]',
  reply text,
  edited boolean,
  created_at timestamptz NOT NULL DEFAULT now(),
  sent_at timestamptz);
CREATE INDEX ai_reply_examples_team_sent ON ai_reply_examples (team_id, sent_at DESC)
  WHERE reply IS NOT NULL;"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS ai_reply_examples; \
                   ALTER TABLE team_ai DROP COLUMN IF EXISTS learn, DROP COLUMN IF EXISTS voice;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
