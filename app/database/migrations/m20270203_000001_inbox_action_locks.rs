use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Who is doing an action on an inbox item right now, and until when it is theirs
// (`database::action_lock`). A row lives as long as the action; what a dead process left is taken
// over after `until`, or goes with its item.
const UP: &str = "SET LOCAL lock_timeout = '10s';
CREATE TABLE inbox_action_locks (
  inbox_item_id uuid NOT NULL REFERENCES inbox_items (id) ON DELETE CASCADE,
  action text NOT NULL,
  holder uuid NOT NULL,
  until timestamptz NOT NULL,
  PRIMARY KEY (inbox_item_id, action));";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
