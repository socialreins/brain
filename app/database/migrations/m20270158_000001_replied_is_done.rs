use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Once, with the change that marks a comment or mention done when it is answered, from here
// (`inbox::send`) or on the network (`inbox::answered_elsewhere`), even when someone wrote under it
// after the reply (that newer comment is its own open item). An open comment or mention that already
// has an answer is done. Repeating it changes nothing.
use crate::database::backfills::replied_is_done::BACKFILL;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(BACKFILL).await.map(|_| ())
}
