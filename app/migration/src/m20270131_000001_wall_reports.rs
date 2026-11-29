use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Abuse handling for the public wall (`/wall/<team>`), matching the public pages' reports and
// take-down. A report now names either a post page (`kind = 'page'`, its `page_id` and `code`) or
// a team's wall (`kind = 'wall'`, its `team_id` and the team's address in `target`), and never
// both. One reporter (their normalised email) reports one wall once: the partial unique index
// stores the first and ignores a repeat. `teams.wall_hidden` is an admin's take-down: the wall
// answers 404 while it is on, the team cannot clear it, and `wall_hidden_at` records when it
// started so the console and the log have the date.
const UP: &str = r#"ALTER TABLE teams ADD COLUMN wall_hidden boolean NOT NULL DEFAULT false;
ALTER TABLE teams ADD COLUMN wall_hidden_at timestamptz;
ALTER TABLE page_reports ADD COLUMN kind text NOT NULL DEFAULT 'page'
    CHECK (kind IN ('page', 'wall'));
ALTER TABLE page_reports ADD COLUMN target text;
ALTER TABLE page_reports ADD COLUMN team_id uuid REFERENCES teams (id) ON DELETE CASCADE;
ALTER TABLE page_reports ALTER COLUMN page_id DROP NOT NULL;
UPDATE page_reports r SET target = p.code, team_id = p.team_id
    FROM post_pages p WHERE p.id = r.page_id;
ALTER TABLE page_reports ALTER COLUMN target SET NOT NULL;
ALTER TABLE page_reports ADD CONSTRAINT page_reports_named CHECK (
    (kind = 'page' AND page_id IS NOT NULL)
    OR (kind = 'wall' AND team_id IS NOT NULL));
CREATE UNIQUE INDEX page_reports_wall_reporter ON page_reports (target, contact)
    WHERE kind = 'wall' AND contact IS NOT NULL;
CREATE INDEX page_reports_team_idx ON page_reports (team_id, created_at DESC)"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP INDEX IF EXISTS page_reports_team_idx;
DROP INDEX IF EXISTS page_reports_wall_reporter;
ALTER TABLE page_reports DROP CONSTRAINT IF EXISTS page_reports_named;
ALTER TABLE page_reports DROP COLUMN IF EXISTS team_id;
ALTER TABLE page_reports DROP COLUMN IF EXISTS target;
ALTER TABLE page_reports DROP COLUMN IF EXISTS kind;
ALTER TABLE teams DROP COLUMN IF EXISTS wall_hidden_at;
ALTER TABLE teams DROP COLUMN IF EXISTS wall_hidden;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
