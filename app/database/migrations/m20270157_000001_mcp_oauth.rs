use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// MCP sign-in with OAuth (gap audit row 18). `oauth_clients` are the MCP clients that registered
// themselves (public clients, no secret); `oauth_codes` the one-time codes of the consent page,
// stored as a hash, 10 minutes. The token a code turns into is an ordinary `api_tokens` row, so
// nothing else changes. Additive only: the old brain ignores both tables.
const UP: &str = r#"
CREATE TABLE oauth_clients (
  id uuid PRIMARY KEY,
  name text NOT NULL,
  redirect_uris jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  last_used_at timestamptz);
CREATE TABLE oauth_codes (
  code_hash text PRIMARY KEY,
  client_id uuid NOT NULL REFERENCES oauth_clients (id) ON DELETE CASCADE,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  user_id uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
  redirect_uri text NOT NULL,
  code_challenge text NOT NULL,
  read_only boolean NOT NULL,
  expires_at timestamptz NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX oauth_codes_expires ON oauth_codes (expires_at);"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
