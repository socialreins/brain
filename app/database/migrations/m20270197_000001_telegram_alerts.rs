use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Team alerts can go to a Telegram chat, beside Slack and Discord. The new rule is wider than the
// old one, so every row already there passes it.
const UP: &str = "ALTER TABLE chat_channels DROP CONSTRAINT IF EXISTS chat_channels_kind_check;
ALTER TABLE chat_channels ADD CONSTRAINT chat_channels_kind_check \
    CHECK (kind IN ('slack', 'discord', 'telegram'));";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
