use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The third Cloud plan, Agency (decision 0043): 100 accounts, unlimited members, 50 inboxes, automation,
// 25,000 contacts, 1,000 AI replies a month on our key and the daily learning run. A row only: nobody can
// buy it until its Stripe prices are set, and an admin can comp it.
const UP: &str = r#"INSERT INTO plans (id, name, max_accounts, max_members, automation, max_contacts, max_inboxes, ai_monthly, learn_daily)
VALUES ('agency', 'Agency', 100, NULL, true, 25000, 50, 1000, true)
ON CONFLICT (id) DO NOTHING;"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
