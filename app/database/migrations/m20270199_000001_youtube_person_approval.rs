use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// YouTube posts already scheduled through an API token (no `created_by`) wait for a person too,
// and their owners and admins are told.
const UP: &str = "WITH held AS ( \
    UPDATE posts SET approval = 'pending', approval_at = NULL \
    WHERE platform = 'youtube' AND status = 'scheduled' AND created_by IS NULL \
      AND approval_by IS NULL AND approval IS DISTINCT FROM 'rejected' \
    RETURNING id, team_id) \
INSERT INTO post_notices (post_id, team_id, kind, created_at) \
SELECT id, team_id, 'awaiting_approval', clock_timestamp() FROM held \
ON CONFLICT (post_id, kind) DO NOTHING;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
