use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A list's playlist on a network (`playlists.rs`): one row per list and account, made the first
// time a post of the list publishes there. `remote_id` is the network's playlist id; `synced` is
// the title, description and privacy last sent, so a changed list is sent again, and `synced_at`
// when, so quick renames go out as one update. `playlist_writes` is every write call made, by
// team, with its YouTube quota units: the day's budgets are sums over it. `started_at` is
// when the first create call went out: a create whose answer was lost is looked up from it, never
// sent twice. `error`, `attempts` and `retry_at` are the last failure and its back-off
// (`retry_at = 'infinity'` waits for a person). Items are the list's published videos already in
// the playlist; `remote_id` null is a video the network no longer has. Deleting a list or
// disconnecting an account drops the rows and never touches the network's playlist. A list that
// already holds published videos when this runs gets no playlist by itself: its row waits for a
// person's Retry, so a deploy makes nothing on anyone's channel.
const UP: &str = r#"ALTER TABLE post_lists
  ADD COLUMN description text NOT NULL DEFAULT '',
  ADD COLUMN privacy text NOT NULL DEFAULT 'public'
    CHECK (privacy IN ('public', 'unlisted', 'private'));
CREATE TABLE list_playlists (
  list_id uuid NOT NULL REFERENCES post_lists (id) ON DELETE CASCADE,
  social_account_id uuid NOT NULL REFERENCES social_accounts (id) ON DELETE CASCADE,
  remote_id text,
  synced jsonb,
  synced_at timestamptz,
  started_at timestamptz,
  error text,
  attempts integer NOT NULL DEFAULT 0,
  retry_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (list_id, social_account_id));
CREATE INDEX list_playlists_account_idx ON list_playlists (social_account_id);
CREATE TABLE list_playlist_items (
  list_id uuid NOT NULL,
  social_account_id uuid NOT NULL,
  post_target_id uuid NOT NULL REFERENCES post_targets (id) ON DELETE CASCADE,
  remote_id text,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (list_id, social_account_id, post_target_id),
  FOREIGN KEY (list_id, social_account_id) REFERENCES list_playlists ON DELETE CASCADE);
CREATE INDEX list_playlist_items_target_idx ON list_playlist_items (post_target_id);
CREATE TABLE playlist_writes (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  units integer NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX playlist_writes_at_idx ON playlist_writes (created_at);
INSERT INTO list_playlists (list_id, social_account_id, error, retry_at)
  SELECT DISTINCT i.list_id, a.id,
    'This list is older than playlists. Retry makes its playlist.', 'infinity'::timestamptz
  FROM post_list_items i
  JOIN post_lists l ON l.id = i.list_id AND l.deleted_at IS NULL
  JOIN post_targets t ON t.post_id = i.post_id AND t.status = 'published'
    AND t.remote_id IS NOT NULL
  JOIN social_accounts a ON a.id = t.social_account_id AND a.provider = 'youtube';"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS list_playlist_items, list_playlists, playlist_writes; \
                   ALTER TABLE post_lists DROP COLUMN IF EXISTS description, \
                   DROP COLUMN IF EXISTS privacy;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
