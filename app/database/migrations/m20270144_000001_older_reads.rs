use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The slow pass over older posts (`inbox::older_roots`): Threads, Instagram, Facebook and YouTube
// read a few posts a round that still hold an unanswered comment from the last 30 days but sit
// older than the days their normal pass rereads, for the replies the account wrote on the network
// there. `older_cursor` is the last post a round read, so the next one resumes after it (NULL when
// a round reached the end); `older_at` is when that account's slow pass last ran. One account is
// one network, so one cursor serves its slow pass.
const UP: &str = r#"ALTER TABLE social_accounts
  ADD COLUMN IF NOT EXISTS older_cursor text,
  ADD COLUMN IF NOT EXISTS older_at timestamptz;
CREATE INDEX IF NOT EXISTS inbox_items_older_idx ON inbox_items (social_account_id, root_remote_id)
  WHERE kind = 'comment' AND replied_at IS NULL;"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
