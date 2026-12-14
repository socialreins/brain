use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Telegram (decision 0036 in ArchBoss): `telegram` joins the check on `posts.platform`. The
// check is rebuilt from what it holds now plus `telegram`, so a platform another migration added
// is kept. No table and no column: an account is a `social_accounts` row like any other, its
// bot token sealed in `access_token`. Additive only: the old brain never writes the platform.
const UP: &str = r#"DO $$
DECLARE def text;
BEGIN
  SELECT pg_get_constraintdef(oid) INTO def FROM pg_constraint
    WHERE conrelid = 'posts'::regclass AND conname = 'posts_platform_check';
  IF def IS NOT NULL AND def NOT LIKE '%''telegram''%' THEN
    ALTER TABLE posts DROP CONSTRAINT posts_platform_check;
    EXECUTE 'ALTER TABLE posts ADD CONSTRAINT posts_platform_check '
      || replace(def, 'ARRAY[', 'ARRAY[''telegram''::text, ');
  END IF;
END $$;"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
