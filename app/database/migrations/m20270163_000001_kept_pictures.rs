use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Brain's own small copy of a picture a network only lends out (`pictures.rs`): the picture of a
// post that comments sit under (`kind` `post`, `remote_id` the post's id, as in `inbox_posts`)
// and a Facebook commenter's profile photo (`kind` `avatar`, `remote_id` the person's id).
// Facebook, Instagram and Threads give signed CDN links that stop answering after a few days, so
// the link in `inbox_posts.media_url` is only where the copy is made from.
//
// `name` is the stored file (`pictures/<name>` in the media store) and `url` brain's link to it;
// both NULL until a copy exists. `next_try_at` is when a failed copy is tried again (NULL after
// `ATTEMPTS`: given up) and, for an avatar, when a kept one is asked for again. Additive: the
// brain before this one never reads the table.
const UP: &str = "CREATE TABLE IF NOT EXISTS kept_pictures (
    social_account_id uuid NOT NULL REFERENCES social_accounts(id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('post', 'avatar')),
    remote_id text NOT NULL,
    name text,
    url text,
    attempts integer NOT NULL DEFAULT 0,
    next_try_at timestamptz,
    last_error text,
    copied_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (social_account_id, kind, remote_id)
);
CREATE INDEX IF NOT EXISTS kept_pictures_name_idx ON kept_pictures (name) WHERE name IS NOT NULL;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
