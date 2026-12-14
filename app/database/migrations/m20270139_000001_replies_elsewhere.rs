use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A reply the account wrote on the network itself, outside SocialReins, which the inbox sync
// found under a comment it holds (`inbox::answered_elsewhere`): kept with the comment's replies,
// marked so the reader can say where it was written. It also sets the comment's `replied_at`.
const UP: &str = "ALTER TABLE inbox_replies ADD COLUMN elsewhere boolean NOT NULL DEFAULT false;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
