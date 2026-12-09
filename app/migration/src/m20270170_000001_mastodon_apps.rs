use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Mastodon (decision 0035 in ArchBoss): SocialReins registers itself as an app once on each
// server an account is connected from (`POST /api/v1/apps`), and every later connect on that
// server reuses it. `host` is the normalised server name; `client_secret` is sealed with
// `ENCRYPTION_KEY` like the account tokens; `redirect_uri` is the callback it was registered
// with, so a changed `BRAIN_URL` registers again. `mastodon` joins the check on
// `posts.platform`, rebuilt from what it holds now so a platform another migration added is
// kept. Additive only: the old brain ignores both.
const UP: &str = r#"
CREATE TABLE mastodon_apps (
  host text PRIMARY KEY,
  client_id text NOT NULL,
  client_secret bytea NOT NULL,
  redirect_uri text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now());
DO $$
DECLARE def text;
BEGIN
  SELECT pg_get_constraintdef(oid) INTO def FROM pg_constraint
    WHERE conrelid = 'posts'::regclass AND conname = 'posts_platform_check';
  IF def IS NOT NULL AND def NOT LIKE '%''mastodon''%' THEN
    ALTER TABLE posts DROP CONSTRAINT posts_platform_check;
    EXECUTE 'ALTER TABLE posts ADD CONSTRAINT posts_platform_check '
      || replace(def, 'ARRAY[', 'ARRAY[''mastodon''::text, ');
  END IF;
END $$;"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // The platform stays in the check: rows may hold it.
        let sql = "DROP TABLE IF EXISTS mastodon_apps;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
