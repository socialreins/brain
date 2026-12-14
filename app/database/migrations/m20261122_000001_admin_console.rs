use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// `waitlist_signups.approved_at`: an admin let this email sign up whatever the sign-up rules
// say; existing rows stay unapproved. `signup_settings`: at most one row, the sign-up rules
// saved from the admin console; while it is empty REGISTRATION_DISABLED and SIGNUP_DOMAINS apply.
const UP: &str = "ALTER TABLE waitlist_signups ADD COLUMN approved_at timestamptz;
CREATE TABLE signup_settings (
  id boolean PRIMARY KEY DEFAULT true CHECK (id),
  mode text NOT NULL CHECK (mode IN ('open', 'closed', 'domains')),
  domains jsonb NOT NULL DEFAULT '[]',
  updated_at timestamptz NOT NULL DEFAULT now());";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
