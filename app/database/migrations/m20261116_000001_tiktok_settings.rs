use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// TikTok per-post settings (`posts.tiktok`, null for none): the privacy level the user chose, the
// comment, duet and stitch switches, the commercial content disclosure and the AI-generated flag.
const UP: &str = "ALTER TABLE posts ADD COLUMN tiktok jsonb;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
