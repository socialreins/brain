use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// An OAuth connect attempt (Threads now) shares oauth_states with Google sign-in: `provider`
// names it, and it remembers the team and user that started it, so the callback attaches the
// account to that team. Google rows keep all three NULL. post_media is looked up by its storage
// key when a platform downloads a file from its brain link.
const UP: &str = r#"ALTER TABLE oauth_states
  ADD COLUMN provider text,
  ADD COLUMN team_id uuid REFERENCES teams (id) ON DELETE CASCADE,
  ADD COLUMN user_id uuid REFERENCES users (id) ON DELETE CASCADE;
CREATE INDEX post_media_storage_key_idx ON post_media (storage_key);"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
