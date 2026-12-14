use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// How often a team hears of the comments and mentions still waiting (`inbox_mail::digest`): `off`,
// `daily` (what every team got until now) or `weekly`, which is the default for every team, old
// and new. A weekly digest looks back 7 days and is queued at most once in 7 days, so a row says
// how many days it covers (`inbox_digests.days`). An owner or admin changes it in the team's
// settings (`PATCH /v1/team`, `comment_digest`) and the welcome page offers it to a new team.
const UP: &str = "ALTER TABLE teams ADD COLUMN comment_digest text NOT NULL DEFAULT 'weekly'
    CHECK (comment_digest IN ('off', 'daily', 'weekly'));
ALTER TABLE inbox_digests ADD COLUMN days int NOT NULL DEFAULT 1;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
