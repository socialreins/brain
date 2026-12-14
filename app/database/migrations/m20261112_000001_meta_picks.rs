use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The Facebook Pages (with their tokens) a Meta login granted, sealed with ENCRYPTION_KEY, while
// the user picks which become accounts: one pending pick per user and team, for 15 minutes.
const UP: &str = r#"CREATE TABLE meta_picks (
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  user_id uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
  pages bytea NOT NULL,
  expires_at timestamptz NOT NULL,
  PRIMARY KEY (team_id, user_id)
);"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
