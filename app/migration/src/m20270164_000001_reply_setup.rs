use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A team's own instructions and rules for AI replies, per team and per set (decision 0037 in
// ArchBoss, step 2).
//
// `ai_reply_layers` holds one row a level: the team's (`social_set_id` NULL) and one for each
// set that has its own. `instructions` is free text; NULL on the team's row means "never
// written", and the team's older `team_ai.voice` stands in for it until it is. `rules` is a
// list of `{id, text, checked, check, recognised}` and `rules_off` (a set's row) the ids of
// the team rules the set switched off. `mode` (a set's row) is NULL to follow the team's
// Comment replies switch, or `off` or `suggest` for this set alone. `setup_at` says the level
// finished setup: suggestions answer `409 setup_needed` until the level in effect has it.
// The later learned lines get their own table keyed by this row's id.
//
// A row goes with its team and with its set (cascade), so a purged set takes its layer along.
//
// Teams already using suggestions count as set up: every team whose AI source and Comment
// replies are both on right now gets its team row with `setup_at` set and no instructions, so
// its prompt is the one it had (its voice still stands in). A team that turns them on after
// this runs sets up first.
//
// Additive only, so the old brain keeps serving while this runs: one new table it never reads.
const UP: &str = r#"
CREATE TABLE ai_reply_layers (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  social_set_id uuid REFERENCES social_sets (id) ON DELETE CASCADE,
  mode text CHECK (mode IN ('off', 'suggest')),
  instructions text,
  rules jsonb NOT NULL DEFAULT '[]',
  rules_off jsonb NOT NULL DEFAULT '[]',
  setup_at timestamptz,
  setup_by uuid REFERENCES users (id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now());
CREATE UNIQUE INDEX ai_reply_layers_team ON ai_reply_layers (team_id)
  WHERE social_set_id IS NULL;
CREATE UNIQUE INDEX ai_reply_layers_set ON ai_reply_layers (social_set_id)
  WHERE social_set_id IS NOT NULL;
CREATE INDEX ai_reply_layers_team_sets ON ai_reply_layers (team_id);
CREATE INDEX ai_reply_layers_setup_by ON ai_reply_layers (setup_by) WHERE setup_by IS NOT NULL;"#;

/// Teams already using suggestions when this runs count as set up (public for its test).
pub const ALREADY_USING: &str = "INSERT INTO ai_reply_layers (id, team_id, setup_at) \
  SELECT gen_random_uuid(), team_id, now() FROM team_ai \
  WHERE source <> 'off' AND comment_replies <> 'off' ON CONFLICT DO NOTHING";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        db.execute_unprepared(UP).await?;
        db.execute_unprepared(ALREADY_USING).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS ai_reply_layers;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
