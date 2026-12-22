use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Mastodon in the inbox. `mastodon_synced_at` is when an account's replies and mentions were last
// read (null: never) and `mastodon_cursor` the last notification read. `mastodon_apps.scopes` is
// what SocialReins was registered with on a server: reading notifications needs a scope the
// earlier registrations do not have, so a connect there registers again. The default is what
// those asked for, which is also what an old brain still running writes. Additive only.
const UP: &str = "ALTER TABLE social_accounts ADD COLUMN mastodon_synced_at timestamptz, \
ADD COLUMN mastodon_cursor text; \
ALTER TABLE mastodon_apps ADD COLUMN scopes text NOT NULL \
DEFAULT 'profile write:statuses write:media read:statuses';";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
