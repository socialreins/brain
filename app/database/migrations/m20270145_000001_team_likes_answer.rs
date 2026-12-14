use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// A like (or reaction) a person leaves on a reply we sent answers the comment it answers, when
// the team turns it on (`inbox::liked_reply_answers`). Off for every team there already, so
// nothing changes until a team switches it on. The index looks a liked post up among the replies
// the inbox kept.
const UP: &str = "ALTER TABLE teams ADD COLUMN likes_answer boolean NOT NULL DEFAULT false;
CREATE INDEX inbox_replies_remote_idx ON inbox_replies (remote_id);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
