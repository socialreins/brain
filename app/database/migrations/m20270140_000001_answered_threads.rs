use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The thread lookup `meta_inbox::answered_targets` makes for every reply the account wrote on
// Facebook or Instagram: the comments under a comment.
const INDEX: &str = "CREATE INDEX IF NOT EXISTS inbox_items_parent_idx \
    ON inbox_items (social_account_id, parent_remote_id);";

// Once: replies found on Facebook or Instagram (`elsewhere`) that the first releases kept under
// the top comment, though they name someone who replied in that thread before them (Facebook: the
// name at the start; Instagram: `@handle`, the longest whole match). Such a reply answers every
// comment of that person in the thread instead, and leaves the comment it was kept under unless
// that is theirs too. Replies sent from SocialReins are never touched. Then each touched comment's
// `replied_at` is its latest reply's time, or none.
use crate::database::backfills::answered_threads::REPAIR;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let db = tx;
    db.execute_unprepared(INDEX).await?;
    db.execute_unprepared(REPAIR).await.map(|_| ())
}
