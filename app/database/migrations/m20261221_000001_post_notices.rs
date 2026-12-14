use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Mail about posts that did not go out (decision 0008, Harun 2026-11-23): one row per post and
// kind (`failed`, `partial`, `late`), queued with the change that causes it and claimed by
// setting `sent_at` before it is mailed (`post_mail`).
const UP: &str = "CREATE TABLE post_notices (
    post_id uuid NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    team_id uuid NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('failed', 'partial', 'late')),
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz,
    PRIMARY KEY (post_id, kind)
);
CREATE INDEX post_notices_unsent ON post_notices (created_at) WHERE sent_at IS NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
