use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// One row, a constant sealed with `ENCRYPTION_KEY` the first time brain starts on this database
// (`services::key_check`). Every later start opens it before anything else is read or written, so
// a well-formed key that is not the one that sealed the data is refused at once. Additive only:
// the old brain ignores the table, and no secret is rewritten.
const UP: &str = r#"
CREATE TABLE key_check (
  id boolean PRIMARY KEY DEFAULT true CHECK (id),
  sealed bytea NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now());"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
