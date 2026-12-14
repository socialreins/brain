use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Post metrics: the latest counts of one published target, no history. `fetched_at` is the last
// try (a claim sets it before the network is asked), `attempts` the failed tries in a row and
// `error` why the last one failed; `gone` is a post the platform does not show, asked for again
// a week later, a few times. The index on `post_targets` serves the read of what is due.
const UP: &str = "CREATE TABLE post_metrics (
  target_id uuid PRIMARY KEY REFERENCES post_targets (id) ON DELETE CASCADE,
  post_id uuid NOT NULL REFERENCES posts (id) ON DELETE CASCADE,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  platform text NOT NULL,
  likes bigint,
  comments bigint,
  shares bigint,
  views bigint,
  fetched_at timestamptz NOT NULL,
  error text,
  attempts integer NOT NULL DEFAULT 0);
CREATE INDEX post_metrics_post_idx ON post_metrics (post_id);
CREATE INDEX post_metrics_team_idx ON post_metrics (team_id);
CREATE INDEX post_targets_published_idx ON post_targets (published_at) WHERE status = 'published';";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
