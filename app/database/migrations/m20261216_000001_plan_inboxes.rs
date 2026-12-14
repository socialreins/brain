use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// `plans.max_inboxes`: custom inboxes a team may create ("All" never counts); NULL is unlimited.
// A downgrade keeps the inboxes a team has and only refuses new ones.
const UP: &str = r#"
ALTER TABLE plans ADD COLUMN max_inboxes integer;
UPDATE plans SET max_inboxes = 1 WHERE id = 'scheduler';
UPDATE plans SET max_inboxes = 10 WHERE id = 'automation';"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
