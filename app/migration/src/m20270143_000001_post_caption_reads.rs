use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// How the caption of a post is read (`inbox::captions_due`): a row in `inbox_posts` is the record
// of the one read. `next_try_at` NULL means the read is done, whether the network gave a caption
// or none at all, so no post is ever read twice; a failed read sets `next_try_at` for a later
// attempt, up to `CAPTION_ATTEMPTS` times, and `last_error` says why.
const UP: &str = "ALTER TABLE inbox_posts
    ADD COLUMN IF NOT EXISTS attempts integer NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS next_try_at timestamptz,
    ADD COLUMN IF NOT EXISTS last_error text;
CREATE INDEX IF NOT EXISTS inbox_posts_due_idx ON inbox_posts (social_account_id, next_try_at);
ALTER TABLE youtube_videos ADD COLUMN IF NOT EXISTS description text NOT NULL DEFAULT '';";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP INDEX IF EXISTS inbox_posts_due_idx; ALTER TABLE inbox_posts \
                   DROP COLUMN IF EXISTS attempts, DROP COLUMN IF EXISTS next_try_at, \
                   DROP COLUMN IF EXISTS last_error; \
                   ALTER TABLE youtube_videos DROP COLUMN IF EXISTS description;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
