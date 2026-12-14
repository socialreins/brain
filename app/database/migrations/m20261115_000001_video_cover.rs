use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Video cover: a post's optional cover image URL (`posts.cover`, null for none). Instagram takes
// it with the video; Facebook and YouTube get it after the video is live, so a refusal there
// cannot fail the post and is kept per target as `cover_error` (null: set, or none to set).
const UP: &str = "ALTER TABLE posts ADD COLUMN cover text;
ALTER TABLE post_targets ADD COLUMN cover_error text;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
