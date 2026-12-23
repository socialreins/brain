use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// Abuse handling for link in bio pages (`/l/<handle>`), as post pages and walls have it: a report
// (`page_reports`, `kind = 'bio'`) and an admin's take-down (`bio_pages.taken_down_at`, which the
// team cannot clear). A deleted page keeps its reports, with the handle in `target`. One reporter
// (their normalised email) reports one page once.
const UP: &str = r#"ALTER TABLE bio_pages ADD COLUMN taken_down_at timestamptz;
ALTER TABLE page_reports ADD COLUMN bio_id uuid REFERENCES bio_pages (id) ON DELETE SET NULL;
ALTER TABLE page_reports DROP CONSTRAINT page_reports_kind_check;
ALTER TABLE page_reports ADD CONSTRAINT page_reports_kind_check
    CHECK (kind IN ('page', 'wall', 'bio'));
ALTER TABLE page_reports DROP CONSTRAINT page_reports_named;
ALTER TABLE page_reports ADD CONSTRAINT page_reports_named CHECK (
    (kind = 'page' AND page_id IS NOT NULL)
    OR (kind IN ('wall', 'bio') AND team_id IS NOT NULL));
CREATE UNIQUE INDEX page_reports_bio_reporter ON page_reports (bio_id, contact)
    WHERE kind = 'bio' AND contact IS NOT NULL"#;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
