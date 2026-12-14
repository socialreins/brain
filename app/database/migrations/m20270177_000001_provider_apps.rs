use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The apps a site admin registered at each network (Meta, Threads, LinkedIn, X, TikTok,
// Pinterest, Google), saved from the admin console instead of set as environment variables. A
// saved row replaces the environment's id and secret for that provider. `client_secret` and
// `extra` (Meta's and Threads' webhook verify token) are sealed with `ENCRYPTION_KEY` like the
// account tokens; `client_id` is public (it is in every authorize link). Additive only: the old
// brain ignores the table.
const UP: &str = r#"
CREATE TABLE provider_apps (
  provider text PRIMARY KEY
    CHECK (provider IN ('meta', 'threads', 'linkedin', 'x', 'tiktok', 'pinterest', 'google')),
  client_id text NOT NULL,
  client_secret bytea NOT NULL,
  extra bytea,
  updated_at timestamptz NOT NULL DEFAULT now(),
  updated_by uuid REFERENCES users (id) ON DELETE SET NULL);"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
