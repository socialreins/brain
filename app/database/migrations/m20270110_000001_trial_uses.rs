use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// One free trial per person, not per team (decision 0015): a row per person key (`email::person_key`)
// whose trial began. No foreign key: the record must outlive the team and the user. Teams that
// already had a trial are not backfilled: billing is not on in production, so none exist.
const UP: &str = r#"CREATE TABLE trial_uses (
  person_key text PRIMARY KEY,
  team_id uuid,
  used_at timestamptz NOT NULL DEFAULT now()
)"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
