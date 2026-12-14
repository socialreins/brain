use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A post group: the posts one `POST /v1/post-groups` call made, one per platform, sharing a
// group_id. Single posts keep it null.
const UP: &str = "ALTER TABLE posts ADD COLUMN group_id uuid;
CREATE INDEX posts_team_group_idx ON posts (team_id, group_id) WHERE group_id IS NOT NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
