use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Instagram per-post settings (decision 0033): `{"trial_reel": "MANUAL" | "SS_PERFORMANCE"}`
// publishes the Reel as a trial reel. Additive: a nullable column, null for every existing post
// (a normal post), and the old brain ignores it while it still runs during a deploy.
const UP: &str = "ALTER TABLE posts ADD COLUMN instagram jsonb";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
