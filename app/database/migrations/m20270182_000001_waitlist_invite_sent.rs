use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When the invite mail went out (`approve`, the batch invite and `resend-invite` set it only when
// the mail was sent), so the waitlist page can say "Invite sent" or "Invite email not sent" and
// offer a resend. Additive and nullable: the ALTER is metadata only. Nobody can say whether the
// mail of an earlier approval went out (the old code kept the approval either way), so an
// approved row counts as invited when it was approved; the UPDATE touches only the few approved
// rows of a small table. A resend stays possible for every approved row.
const UP: &str = "ALTER TABLE waitlist_signups ADD COLUMN invite_sent_at timestamptz;
UPDATE waitlist_signups SET invite_sent_at = approved_at WHERE approved_at IS NOT NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
