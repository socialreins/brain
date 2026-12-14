use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Emails are stored lowercased by the app; the CHECK keeps that true for any other writer.
const UP: &str = r#"CREATE TABLE waitlist_signups (
  id uuid PRIMARY KEY,
  email text NOT NULL UNIQUE CHECK (email = lower(email)),
  source text,
  created_at timestamptz NOT NULL DEFAULT now());"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
