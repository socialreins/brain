use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// When the person on the other side last read a Meta DM conversation (`message_reads`, the
// `read` event's watermark). It sits on the DM items of one conversation, since the item read
// answers one item and must say whether our last reply was seen. A later read moves it forward
// and an older one changes nothing. `if not exists` because a mixed fleet may run the read
// before the write.
const UP: &str = "ALTER TABLE inbox_items ADD COLUMN IF NOT EXISTS read_by_them_at timestamptz;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
