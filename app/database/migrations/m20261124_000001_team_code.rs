use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// `teams.code`: the team's address in the web app (`/t/<code>/...`). Six characters from
// `socialreins_core::team::CODE_ALPHABET` (no 0, o, 1, l, i), lowercase, unique, never changed.
// Existing teams get a random one here, drawn again on the rare clash; new teams get theirs
// from the app.
/// Gives every team without a code a random one. Idempotent.
use crate::database::backfills::team_code::BACKFILL;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let db = tx;
    db.execute_unprepared("ALTER TABLE teams ADD COLUMN code text UNIQUE;")
        .await?;
    db.execute_unprepared(BACKFILL).await?;
    let sql = "ALTER TABLE teams ALTER COLUMN code SET NOT NULL;
ALTER TABLE teams ADD CONSTRAINT teams_code_format CHECK (code ~ '^[2-9a-hjkmnp-z]{6}$');";
    db.execute_unprepared(sql).await.map(|_| ())
}
