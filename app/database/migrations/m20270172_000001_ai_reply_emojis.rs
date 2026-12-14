use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// AI comment replies may use the odd emoji where it fits, so the replies read lively. On for every
// team (including one that already saved its AI settings): a team switches it off with
// `features.comment_replies.emojis` of `PUT /v1/team/ai`.
const UP: &str = "ALTER TABLE team_ai ADD COLUMN emojis boolean NOT NULL DEFAULT true;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
