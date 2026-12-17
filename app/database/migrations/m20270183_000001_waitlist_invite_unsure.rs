use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When an invite mail may have gone out but nobody could confirm it (the provider did not answer
// in time), so the waitlist page can keep saying "Invite email unconfirmed" and ask before a
// resend after a reload. Additive and nullable: the ALTER is metadata only. Rows from before have
// no such time: nobody can say whether an earlier unanswered mail went out.
const UP: &str = "ALTER TABLE waitlist_signups ADD COLUMN invite_unsure_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
