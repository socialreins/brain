use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Thread posts: a post's follow-up parts (`[{body, media}]`), each a reply to the one before.
// Per target, the root stays in remote_id (plus remote_cid, which a reply names) and every
// published part is appended to parts (`[{remote_id, cid, remote_url, published_at}]`) the
// moment the platform takes it, so a cut-off run shows how far it got.
const UP: &str = "ALTER TABLE posts ADD COLUMN thread jsonb NOT NULL DEFAULT '[]'
  CHECK (jsonb_typeof(thread) = 'array');
ALTER TABLE post_targets ADD COLUMN remote_cid text,
  ADD COLUMN parts jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(parts) = 'array');";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
