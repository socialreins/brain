use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The post a comment or mention sits under when it is not one of ours (`posts`): its text, first
// image and link as the network gave them, read once when the inbox sync first meets the post
// and then shown with every comment under it (`controllers::inbox::post_context`), so a page
// load never calls a network. Kept per account, as the account saw it. Gone with the account.
const UP: &str = "CREATE TABLE inbox_posts (
    social_account_id uuid NOT NULL REFERENCES social_accounts(id) ON DELETE CASCADE,
    remote_id text NOT NULL,
    text text NOT NULL DEFAULT '',
    media_url text,
    url text,
    posted_at timestamptz,
    fetched_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (social_account_id, remote_id)
);";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
