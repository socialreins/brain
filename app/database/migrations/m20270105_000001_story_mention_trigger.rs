use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The `story_mention` trigger: an Instagram DM that is someone mentioning the account in a story.
const UP: &str = "ALTER TABLE automations DROP CONSTRAINT automations_trigger_check,
  ADD CONSTRAINT automations_trigger_check CHECK (trigger IN ('button_clicked',
    'comment_received', 'dm_received', 'mention_received', 'new_follower', 'story_mention',
    'story_reply'));";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
