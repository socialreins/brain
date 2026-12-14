use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Pinterest: per-post settings (`posts.pinterest`, null for none: the board, title and link) and
// the platform in the check on `posts.platform`. The check is rebuilt from what it holds now plus
// `pinterest`, so a platform another migration added is kept.
const UP: &str = r#"ALTER TABLE posts ADD COLUMN pinterest jsonb;
DO $$
DECLARE def text;
BEGIN
  SELECT pg_get_constraintdef(oid) INTO def FROM pg_constraint
    WHERE conrelid = 'posts'::regclass AND conname = 'posts_platform_check';
  IF def IS NOT NULL AND def NOT LIKE '%''pinterest''%' THEN
    ALTER TABLE posts DROP CONSTRAINT posts_platform_check;
    EXECUTE 'ALTER TABLE posts ADD CONSTRAINT posts_platform_check '
      || replace(def, 'ARRAY[', 'ARRAY[''pinterest''::text, ');
  END IF;
END $$;"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
