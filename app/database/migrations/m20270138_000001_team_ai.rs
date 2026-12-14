use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A team's AI settings (decision 0024 in ArchBoss): where AI calls go (`off`, `ours` or `own`),
// the team's tone, and the Comment replies feature (`off`, `suggest` or `auto`, the automation
// `auto` runs as). A team's own key may name an Anthropic- or OpenAI-compatible endpoint and a
// model. Add only: an old brain ignores all of it. Teams that already use AI keep it: a team
// with a key is `own`, a team with an AI automation is `ours`, every other team starts `off`.
const UP: &str = r#"
ALTER TABLE team_ai_keys ADD COLUMN base_url text, ADD COLUMN model text;
CREATE TABLE team_ai (
  team_id uuid PRIMARY KEY REFERENCES teams (id) ON DELETE CASCADE,
  source text NOT NULL DEFAULT 'off' CHECK (source IN ('off', 'ours', 'own')),
  tone text,
  comment_replies text NOT NULL DEFAULT 'off'
    CHECK (comment_replies IN ('off', 'suggest', 'auto')),
  skip_handled boolean NOT NULL DEFAULT true,
  auto_automation_id uuid REFERENCES automations (id) ON DELETE SET NULL,
  updated_at timestamptz NOT NULL DEFAULT now());
INSERT INTO team_ai (team_id, source) SELECT team_id, 'own' FROM team_ai_keys;
INSERT INTO team_ai (team_id, source)
  SELECT DISTINCT team_id, 'ours' FROM automations
  WHERE actions::text LIKE '%"ai\_%' OR COALESCE(steps::text, '') LIKE '%"ai\_%'
    OR conditions->>'question' = 'true'
    OR COALESCE(conditions->'sentiment', '[]'::jsonb) <> '[]'::jsonb
  ON CONFLICT (team_id) DO NOTHING;"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
