use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The server settings an admin saves from the admin console instead of setting environment
// variables (`app/src/settings.rs` lists them). A secret is sealed with `ENCRYPTION_KEY` like
// the account tokens (`sealed`), anything else is stored as it is (`value`): exactly one of the
// two is set. Additive only: the old brain ignores the table.
const UP: &str = r#"
CREATE TABLE app_settings (
  key text PRIMARY KEY,
  value text,
  sealed bytea,
  updated_at timestamptz NOT NULL DEFAULT now(),
  updated_by uuid REFERENCES users (id) ON DELETE SET NULL,
  CHECK ((value IS NULL) <> (sealed IS NULL)));"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
