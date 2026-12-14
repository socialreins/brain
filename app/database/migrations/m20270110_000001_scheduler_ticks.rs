use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When the publish loop last ran, and the last stretch it missed (`down_from` to `down_to`):
// brain's own downtime. `post_lateness` is how late a post is once that stretch is taken off,
// so an outage of ours never turns the posts due in it into drafts (decision 0008).
const UP: &str = "CREATE TABLE scheduler_ticks (
  name text PRIMARY KEY,
  at timestamptz NOT NULL,
  down_from timestamptz,
  down_to timestamptz);
CREATE FUNCTION post_lateness(due timestamptz) RETURNS interval LANGUAGE sql STABLE AS $$
  SELECT now() - due - GREATEST(
    LEAST(now(), COALESCE(w.down_to, now())) - GREATEST(due, COALESCE(w.down_from, now())),
    interval '0')
  FROM (SELECT 1) one LEFT JOIN scheduler_ticks w ON w.name = 'publish'
$$;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
