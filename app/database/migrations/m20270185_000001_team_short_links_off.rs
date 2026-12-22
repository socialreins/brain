use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When an admin switched all of a team's short links off (null: they are on). Kept apart from
// `short_links.disabled_at`, so links made later are off too, and giving the team its links back
// leaves a link that was switched off by itself off. Additive only.
const UP: &str = "ALTER TABLE teams ADD COLUMN short_links_off_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
