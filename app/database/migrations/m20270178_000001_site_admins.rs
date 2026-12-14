use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The people a site admin named as admins in the admin console, besides `ADMIN_EMAILS` and
// `OWNER_EMAIL`. The email need not belong to a user yet: it may sign up and is an admin from
// then on. Additive only: the old brain ignores the table.
const UP: &str = r#"
CREATE TABLE site_admins (
  email text PRIMARY KEY,
  added_at timestamptz NOT NULL DEFAULT now(),
  added_by uuid REFERENCES users (id) ON DELETE SET NULL);"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
