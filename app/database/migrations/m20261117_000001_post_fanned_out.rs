use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// `posts.fanned_out`: the post's targets were created, one per account of its platform in its set
// at that time. A retry re-queues existing targets only, so an account added to the set later
// never gets a target (and a post) it was not part of.
const UP: &str = "ALTER TABLE posts ADD COLUMN fanned_out boolean NOT NULL DEFAULT false; \
    UPDATE posts SET fanned_out = true WHERE EXISTS \
    (SELECT 1 FROM post_targets t WHERE t.post_id = posts.id);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
