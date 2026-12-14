use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A DM conversation is every `dm` item of one account and contact: this index reads one, newest
// first, and finds the items a change of the whole conversation reaches.
const UP: &str = "CREATE INDEX inbox_items_conversation_idx ON inbox_items \
    (team_id, social_account_id, contact_id, received_at DESC, id DESC) WHERE kind = 'dm'";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
