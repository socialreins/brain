use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The third Cloud plan, Agency (decision 0043): 100 accounts, unlimited members, 50 inboxes, automation,
// 25,000 contacts, 1,000 AI replies a month on our key and the daily learning run. A row only: nobody can
// buy it until its Stripe prices are set, and an admin can comp it.
const UP: &str = r#"INSERT INTO plans (id, name, max_accounts, max_members, automation, max_contacts, max_inboxes, ai_monthly, learn_daily)
VALUES ('agency', 'Agency', 100, NULL, true, 25000, 50, 1000, true)
ON CONFLICT (id) DO NOTHING;"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // A team on the plan is moved to Scheduler and Automation first, so the row can go.
        let sql = "UPDATE subscriptions SET plan_id = 'automation' WHERE plan_id = 'agency';
            DELETE FROM plans WHERE id = 'agency'";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
