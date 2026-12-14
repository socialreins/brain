use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// `team_slug_holds` was replaced by `team_slug_history` (m20270103), which copied its rows and left
// the table "for one release" so an instance running during that deploy would not fail on it.
// Nothing in brain or web reads or writes it any more (grep of both repos), and its rows were
// copied then.

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared("DROP TABLE IF EXISTS team_slug_holds")
        .await
        .map(|_| ())
}
