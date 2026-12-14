use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Files uploaded from the user's device for posts (decision 0008, Harun 2026-11-23). The file
// is in the media store under `storage_key` (`uploads/<team>/<id>`); a post names it by its
// brain link (`url`). A row is written `pending`, its size the most the file may take, before
// the file streams in, so uploads in progress count against the team's quota. The hourly sweep
// deletes one that is a day old and that no post of its team that may still publish names.
const UP: &str = r#"CREATE TABLE media_uploads (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  storage_key text NOT NULL UNIQUE,
  url text NOT NULL,
  content_type text NOT NULL,
  size bigint NOT NULL,
  pending boolean NOT NULL DEFAULT false,
  created_by uuid REFERENCES users (id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX media_uploads_team_idx ON media_uploads (team_id, created_at);"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
