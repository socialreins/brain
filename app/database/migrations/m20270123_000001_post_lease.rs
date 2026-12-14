use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A live process's hold on a team's publishing place (decision 0009). `claim` sets it to two
// minutes ahead and the process running the post renews it every 30 seconds, so a team's cap
// holds across replicas and a crashed process's places free once the lease runs out. The partial
// index serves the count of a team's live leases (`publish::claim`).
const UP: &str = r#"ALTER TABLE posts ADD COLUMN lease_until timestamptz;
CREATE INDEX posts_lease_idx ON posts (team_id) WHERE status = 'queued';"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
