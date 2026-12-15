use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Google Drive for media (decision 0047 in ArchBoss): one row a team. `enabled` is the team's
// switch (off until an owner or admin turns it on). The connection is one Google account of the
// team: `connection_id` names it in the references posts hold (stable while the same Google account
// reconnects, new for another account, null once disconnected), the refresh token is sealed
// with `ENCRYPTION_KEY`, and `broken_at` is set when Google refuses the token. Additive only.
const UP: &str = r#"
CREATE TABLE team_media_drive (
  team_id uuid PRIMARY KEY REFERENCES teams (id) ON DELETE CASCADE,
  enabled boolean NOT NULL DEFAULT false,
  connection_id uuid,
  google_sub text,
  account_email text,
  refresh_token bytea,
  connected_by uuid REFERENCES users (id) ON DELETE SET NULL,
  connected_at timestamptz,
  broken_at timestamptz,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CHECK ((connection_id IS NULL) = (refresh_token IS NULL))
);"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
