use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The learning run and learned lines for AI replies (decision 0037 in ArchBoss, step 3).
//
// `ai_reply_learning_runs` holds one row for each level a run looked at (the team's level and
// each set's own), keyed to the level's `ai_reply_layers` row. The rows of one trigger share
// `batch_id`. `trigger` is `schedule` or `manual`; `status` is `running` while the model is
// asked, then `done`, `skipped_no_credits`, `skipped_no_evidence` or `failed`, with `reason`
// saying why. `evidence` holds the counts the model was shown, `changes` what the run added,
// removed and reworded, `cost` the AI calls it was charged (0 or 1) and `charged` what paid
// (`plan`, `credit`, `daily_cap`, `own_key` or `free`). One run a level at a time: the partial
// unique index on `layer_id` for `running` rows is the lock between a scheduled run and
// "Update now".
//
// `ai_reply_learned_lines` holds one row a learned line, keyed to the level's row. `state` is
// `active`, `deleted` (by a person, or turned into a rule) or `removed` (by a run). `pinned`
// and `edited` lines are a person's and no run changes them; `verdict` (`right`, `wrong`, NULL
// for none) is a person's word for the next run. Rows that are not `active` are kept so a run
// is told what not to propose again; the run prunes them to the newest few.
//
// Both go with the level's row, so with the set and with the team (cascade).
//
// `team_ai.learn_schedule` (NULL is off, `weekly`, `daily`) is the team's schedule and
// `learn_next_at` when its next scheduled run is due. `plans.learn_daily` says a plan may pick
// `daily` (NULL is no): the top plan only.
//
// Additive only, so the old brain keeps serving while this runs: two new tables it never
// reads and nullable columns without a default (no rewrite; its statements name their
// columns). The check on `team_ai` is added NOT VALID and validated after.
const UP: &str = r#"
CREATE TABLE ai_reply_learning_runs (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  layer_id uuid NOT NULL REFERENCES ai_reply_layers (id) ON DELETE CASCADE,
  batch_id uuid NOT NULL,
  trigger text NOT NULL CHECK (trigger IN ('schedule', 'manual')),
  status text NOT NULL CHECK (status IN
    ('running', 'done', 'skipped_no_credits', 'skipped_no_evidence', 'failed')),
  reason text,
  evidence jsonb NOT NULL DEFAULT '{}',
  changes jsonb NOT NULL DEFAULT '{}',
  input_tokens integer,
  output_tokens integer,
  cost integer NOT NULL DEFAULT 0,
  charged text,
  model text,
  created_by uuid REFERENCES users (id) ON DELETE SET NULL,
  started_at timestamptz NOT NULL DEFAULT now(),
  finished_at timestamptz);
CREATE INDEX ai_reply_learning_runs_layer ON ai_reply_learning_runs (layer_id, started_at DESC);
CREATE INDEX ai_reply_learning_runs_team ON ai_reply_learning_runs (team_id, started_at DESC);
CREATE UNIQUE INDEX ai_reply_learning_runs_running ON ai_reply_learning_runs (layer_id)
  WHERE status = 'running';
CREATE INDEX ai_reply_learning_runs_created_by ON ai_reply_learning_runs (created_by)
  WHERE created_by IS NOT NULL;
CREATE TABLE ai_reply_learned_lines (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  layer_id uuid NOT NULL REFERENCES ai_reply_layers (id) ON DELETE CASCADE,
  text text NOT NULL,
  state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'deleted', 'removed')),
  pinned boolean NOT NULL DEFAULT false,
  edited boolean NOT NULL DEFAULT false,
  verdict text CHECK (verdict IN ('right', 'wrong')),
  position integer NOT NULL DEFAULT 0,
  run_id uuid REFERENCES ai_reply_learning_runs (id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX ai_reply_learned_lines_layer ON ai_reply_learned_lines (layer_id, state, position);
CREATE INDEX ai_reply_learned_lines_team ON ai_reply_learned_lines (team_id);
CREATE INDEX ai_reply_learned_lines_run ON ai_reply_learned_lines (run_id)
  WHERE run_id IS NOT NULL;
ALTER TABLE team_ai ADD COLUMN learn_schedule text, ADD COLUMN learn_next_at timestamptz;
ALTER TABLE team_ai ADD CONSTRAINT team_ai_learn_schedule_check
  CHECK (learn_schedule IN ('weekly', 'daily')) NOT VALID;
ALTER TABLE team_ai VALIDATE CONSTRAINT team_ai_learn_schedule_check;
ALTER TABLE plans ADD COLUMN learn_daily boolean;
UPDATE plans SET learn_daily = true WHERE id = 'automation';"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE plans DROP COLUMN IF EXISTS learn_daily; \
                   ALTER TABLE team_ai DROP COLUMN IF EXISTS learn_schedule, \
                   DROP COLUMN IF EXISTS learn_next_at; \
                   DROP TABLE IF EXISTS ai_reply_learned_lines; \
                   DROP TABLE IF EXISTS ai_reply_learning_runs;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
