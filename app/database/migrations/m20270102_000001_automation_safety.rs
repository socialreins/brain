use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Safety for automations. `teams.automations_paused` is the team's "pause all automations"
// switch: while on, no automation sends and a waiting run ends. `cooldown_minutes` keeps one
// automation from answering the same person again for that long, and `daily_cap` bounds one
// automation's runs a day (both null: off, only the team's daily cap applies).
const UP: &str = "ALTER TABLE teams ADD COLUMN automations_paused boolean NOT NULL DEFAULT false;
ALTER TABLE automations ADD COLUMN cooldown_minutes integer, ADD COLUMN daily_cap integer;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
