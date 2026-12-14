use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The team's own logo above its newsletters: a public `https` image link, optional.
// `teams.newsletter_sender_logo` is set with the sender details, and a start copies it onto
// the newsletter (`newsletters.sender_logo`) as it does the name and address. brain never
// fetches it: it is only the `src` of an image in the mail.
const UP: &str = "ALTER TABLE teams ADD COLUMN newsletter_sender_logo text;
ALTER TABLE newsletters ADD COLUMN sender_logo text;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
