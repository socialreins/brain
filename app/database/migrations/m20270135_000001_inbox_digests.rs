use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The daily waiting digest (`inbox_mail::digest`): one row a team a day, queued once at 08:00
// UTC and mailed in the background with the same claim and retry path as an assignment notice.
// `UNIQUE (team_id, day)` is what makes a second round the same day send nothing. A row whose
// day has passed is dropped without a mail (`send_digest`), so a retry that crossed midnight
// cannot describe the wrong day.
const UP: &str = "CREATE TABLE inbox_digests (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    team_id uuid NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    day date NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz,
    tries int NOT NULL DEFAULT 0,
    retry_at timestamptz,
    UNIQUE (team_id, day)
);
CREATE INDEX inbox_digests_unsent ON inbox_digests (created_at) WHERE sent_at IS NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
