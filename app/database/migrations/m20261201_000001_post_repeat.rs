use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Repeating posts: `posts.repeat` is null or `{"every", "interval", "until", "remaining"}` (and
// `day`, the day of the month a monthly rule aims for after a short month). The publish claim
// reads it once, makes the next copy and clears it. The index serves the per-team cap.

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let sql = "ALTER TABLE posts ADD COLUMN repeat jsonb;
CREATE INDEX posts_repeat ON posts (team_id) WHERE repeat IS NOT NULL;";
    tx.execute_unprepared(sql).await.map(|_| ())
}
