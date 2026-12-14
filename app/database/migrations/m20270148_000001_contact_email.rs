use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A contact can come from a team's spreadsheet (`POST /v1/contacts/import`), which may carry an
// email. It is the team's own record, never used to write to anyone, and no inbox item sets it.
const UP: &str = "ALTER TABLE contacts ADD COLUMN email text;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
