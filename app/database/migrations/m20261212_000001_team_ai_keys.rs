use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A team's own AI provider key (BYOK), for AI steps in automations and AI replies. `key` is
// sealed with the app cipher like account tokens; `last4` is the only part ever shown again.
const UP: &str = r#"
CREATE TABLE team_ai_keys (
  team_id uuid PRIMARY KEY REFERENCES teams (id) ON DELETE CASCADE,
  provider text NOT NULL CHECK (provider IN ('anthropic', 'openai')),
  key bytea NOT NULL,
  last4 text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now());"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
