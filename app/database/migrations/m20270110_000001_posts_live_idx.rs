use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The post cap counts the posts of a team that still need something done, a group once
// (`controllers::posts::live_posts`). History (published, deleted) is most of a team's rows after
// a while, so the count reads this partial index, never the history. `lock_timeout`: the index
// build waits for open writers on `posts`, and everything behind it waits for the build; a timeout
// fails this boot instead.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE INDEX posts_live_idx ON posts (team_id, (COALESCE(group_id, id)))
  WHERE status IN ('draft', 'scheduled', 'queued', 'failed');";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
