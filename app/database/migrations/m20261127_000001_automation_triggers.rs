use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// More automation triggers. Bluesky follows are stored as inbox items of kind `follow`, `done`
// from the start so they never show as open work. An Instagram reply to a story is a `dm` with
// `story_reply` set and the story's id and link when Meta gives them. The partial index serves
// the open counts of `GET /v1/inboxes`.
const UP: &str = "ALTER TABLE inbox_items DROP CONSTRAINT inbox_items_kind_check,
  ADD CONSTRAINT inbox_items_kind_check CHECK (kind IN ('comment', 'mention', 'dm', 'follow')),
  ADD COLUMN story_reply boolean NOT NULL DEFAULT false,
  ADD COLUMN story_id text,
  ADD COLUMN story_url text;
CREATE INDEX inbox_items_open_idx ON inbox_items (team_id) WHERE state = 'open';
ALTER TABLE automations DROP CONSTRAINT automations_trigger_check,
  ADD CONSTRAINT automations_trigger_check CHECK (trigger IN ('comment_received',
    'dm_received', 'mention_received', 'new_follower', 'story_reply'));";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
