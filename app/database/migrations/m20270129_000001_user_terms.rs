use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When a person agreed to the Terms of Service and the Privacy Policy, and which version of them
// (`auth::TERMS_VERSION`). A public sign-up records the agreement before the app opens, and a new
// version of the text asks everyone again. Null on a user who signed up before this.
const UP: &str = "ALTER TABLE users ADD COLUMN terms_accepted_at timestamptz,
    ADD COLUMN terms_version text;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
