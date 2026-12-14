use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// An inbox holds accounts (`inbox_accounts`); an account may be in several inboxes. "All" holds
// none and shows every item of the team. Inbox-capable accounts are Bluesky, Facebook and
// Instagram. Each custom inbox keeps what its old scope matched: its `account_ids`, the accounts of
// its live set (both when it had both, as the old filter ANDed them), or every capable account of
// the team, narrowed by its old `platforms`. Then the scope and `platforms` leave `filters`, kept in
// `filters_before_accounts` for `down` only. A team without a custom inbox gets "Inbox" with every
// capable account.
use crate::database::backfills::inbox_accounts::UP;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
