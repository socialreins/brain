use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A post that mentions one of the team's own posts (`{{post:<number>}}`) went out on a target as a
// `quote` of it or as a `repost` alone: the kind, and the original's id (and Bluesky cid) as the
// platform knows it. A repost's `remote_id` names no post of its own: take down undoes it with
// `shared_id`, and metrics and inbox reads skip it. NULL for every other target.
const UP: &str = "SET LOCAL lock_timeout = '10s';
ALTER TABLE post_targets
  ADD COLUMN share text CHECK (share IN ('quote', 'repost')),
  ADD COLUMN shared_id text,
  ADD COLUMN shared_cid text;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
