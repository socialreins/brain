use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Scheduler and Automation takes 30 connected accounts, not 25 (decision 0043, approved by Harun
// 2026-12-10): the references give 30 at the same price. Only a limit moves; no team loses anything.
const UP: &str = "UPDATE plans SET max_accounts = 30 WHERE id = 'automation' AND max_accounts = 25";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
