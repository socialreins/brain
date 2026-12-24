use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A person's reaction to one of our replies. It hangs off the reply (`inbox_reply_id`) as one to
// their own message hangs off the item (`inbox_item_id`): exactly one of the two is set, and each
// has its own one row per person. A server on the version before keeps working: it writes and
// reads rows with an item only.
const UP: &str = "ALTER TABLE inbox_reactions ALTER COLUMN inbox_item_id DROP NOT NULL;
ALTER TABLE inbox_reactions ADD COLUMN inbox_reply_id uuid
  REFERENCES inbox_replies (id) ON DELETE CASCADE;
ALTER TABLE inbox_reactions ADD CONSTRAINT inbox_reactions_inbox_reply_id_author_id_key
  UNIQUE (inbox_reply_id, author_id);
ALTER TABLE inbox_reactions ADD CONSTRAINT inbox_reactions_target_check
  CHECK (num_nonnulls(inbox_item_id, inbox_reply_id) = 1);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
