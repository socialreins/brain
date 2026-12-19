use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Mail when a client answers a review link. One row per answer
// (`review_decisions`), queued with the answer and claimed by setting `sent_at` before it is
// mailed (`mail::review_mail`).
const UP: &str = "CREATE TABLE review_notices (
    decision_id uuid PRIMARY KEY REFERENCES review_decisions(id) ON DELETE CASCADE,
    team_id uuid NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz,
    tries integer NOT NULL DEFAULT 0,
    retry_at timestamptz
);
CREATE INDEX review_notices_unsent ON review_notices (created_at) WHERE sent_at IS NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
