use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Alt text for post images: `posts.media_alt` is a JSON list of strings parallel to `media`
// (null: none); `post_targets.alt_error` says why a network did not get one, which never
// fails the post.
const UP: &str = "ALTER TABLE posts ADD COLUMN media_alt jsonb;
ALTER TABLE post_targets ADD COLUMN alt_error text;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
