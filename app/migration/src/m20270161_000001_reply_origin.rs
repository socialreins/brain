use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Reply origin and kept suggestions (decision 0037 in ArchBoss, step 1).
//
// `ai_reply_suggestion_sets` keeps every set of suggestions shown for an item, one row a
// request, with the Regenerate note that produced it (`ai_reply_examples` holds only the last
// set and no note). Per team; a row goes with its item, its account and its team (cascade), and
// the suggestion call prunes the sets nobody answered after 7 days.
//
// `inbox_replies` says where a sent reply came from: `origin` is `manual`, `ai` (a suggestion
// sent unchanged), `ai_edited` or `automation`, with the set and the position of the suggestion
// it came from and how much of it changed (`edit_ratio`, 0.0 to 1.0). Rows sent before this stay
// NULL: nothing is guessed afterwards.
//
// Additive only, so the old brain keeps serving while this runs: a new table it never reads and
// nullable columns without a default (no rewrite; its inserts name their columns and leave
// these NULL). The check is added NOT VALID and validated after, so no scan runs under the
// table's exclusive lock. `suggestion_set_id` is on purpose no foreign key: the reply's row is
// written after the network took the reply, and must never fail because a set went meanwhile
// (both go with the item anyway, and a set a tagged reply followed is never pruned).
const UP: &str = r#"
CREATE TABLE ai_reply_suggestion_sets (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  social_account_id uuid NOT NULL REFERENCES social_accounts (id) ON DELETE CASCADE,
  inbox_item_id uuid NOT NULL REFERENCES inbox_items (id) ON DELETE CASCADE,
  suggested jsonb NOT NULL,
  feedback text,
  created_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX ai_reply_suggestion_sets_item
  ON ai_reply_suggestion_sets (inbox_item_id, created_at DESC);
CREATE INDEX ai_reply_suggestion_sets_team ON ai_reply_suggestion_sets (team_id, created_at);
CREATE INDEX ai_reply_suggestion_sets_account ON ai_reply_suggestion_sets (social_account_id);
ALTER TABLE inbox_replies
  ADD COLUMN origin text,
  ADD COLUMN suggestion_set_id uuid,
  ADD COLUMN suggestion_index smallint,
  ADD COLUMN edit_ratio real;
ALTER TABLE inbox_replies ADD CONSTRAINT inbox_replies_origin_check
  CHECK (origin IN ('manual', 'ai', 'ai_edited', 'automation')) NOT VALID;
ALTER TABLE inbox_replies VALIDATE CONSTRAINT inbox_replies_origin_check;"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE inbox_replies DROP COLUMN IF EXISTS origin, \
                   DROP COLUMN IF EXISTS suggestion_set_id, \
                   DROP COLUMN IF EXISTS suggestion_index, DROP COLUMN IF EXISTS edit_ratio; \
                   DROP TABLE IF EXISTS ai_reply_suggestion_sets;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
