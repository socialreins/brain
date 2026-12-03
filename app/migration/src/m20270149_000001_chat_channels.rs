use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A team's Slack or Discord channels (an incoming webhook URL each, sealed with ENCRYPTION_KEY;
// `host` and `last4` are what the API shows) and the events each one posts. Deliveries are an
// outbox like `webhook_deliveries`, sent by the same tick; UNIQUE (channel_id, dedupe_key)
// makes each source event post once per channel. `dead_at`: the platform said the webhook is gone
// (404 or 410); nothing is queued or sent until a test message works again. Additive: nothing
// existing changes.
const UP: &str = r#"CREATE TABLE chat_channels (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  kind text NOT NULL CHECK (kind IN ('slack', 'discord')),
  name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 60),
  url bytea NOT NULL,
  host text NOT NULL,
  last4 text NOT NULL,
  events text[] NOT NULL DEFAULT '{}',
  snippets boolean NOT NULL DEFAULT false,
  dead_at timestamptz,
  created_by uuid,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX chat_channels_team_idx ON chat_channels (team_id);
-- Which approval round a post is in, so a second request after a decision posts again.
CREATE TABLE chat_approval_rounds (
  post_id uuid PRIMARY KEY REFERENCES posts (id) ON DELETE CASCADE,
  round integer NOT NULL,
  waiting boolean NOT NULL);
CREATE TABLE chat_deliveries (
  id uuid PRIMARY KEY,
  channel_id uuid NOT NULL REFERENCES chat_channels (id) ON DELETE CASCADE,
  event text NOT NULL,
  dedupe_key text NOT NULL,
  payload jsonb NOT NULL,
  attempts integer NOT NULL DEFAULT 0,
  next_attempt_at timestamptz NOT NULL DEFAULT now(),
  delivered_at timestamptz,
  last_status integer,
  last_error text,
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (channel_id, dedupe_key));
CREATE INDEX chat_deliveries_due_idx ON chat_deliveries (next_attempt_at)
  WHERE delivered_at IS NULL;"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS chat_deliveries, chat_approval_rounds, chat_channels";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
