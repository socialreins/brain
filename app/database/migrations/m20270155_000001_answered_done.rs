use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Once, with the change that marks a comment answered on the network done (`inbox::answered_elsewhere`)
// and treats a comment by another connected account of the team as the team answering
// (`inbox::store_with`). Repeating it changes nothing.
//
// 1. An open comment or mention written by another account the team connected on the same network
//    (by its id there, or its handle in any case) is done and automated, and it answers the
//    comment it is under: kept there as a reply written elsewhere, which answers that comment from
//    its time on, and the comment's AI draft goes.
// 2. An open comment or mention with a reply written elsewhere is done, unless an open item was
//    written under it after its latest such reply (that newer comment stays open and unanswered).
use crate::database::backfills::answered_done::BACKFILL;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(BACKFILL).await.map(|_| ())
}
