use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A testimonial on a team's public wall (`/wall/<team>` in the web app). Nothing is published by
// itself: `published` is only ever set true for a testimonial whose `permission` is `granted`, and
// `published_at` is when it went on the wall, kept while it stays on. Moving the permission away
// from granted takes it off the wall, and so does deleting it.
const UP: &str = "ALTER TABLE testimonials ADD COLUMN published boolean NOT NULL DEFAULT false;
ALTER TABLE testimonials ADD COLUMN published_at timestamptz;
CREATE INDEX testimonials_wall ON testimonials (team_id, published_at DESC, id DESC)
    WHERE published;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP INDEX IF EXISTS testimonials_wall;
ALTER TABLE testimonials DROP COLUMN IF EXISTS published_at;
ALTER TABLE testimonials DROP COLUMN IF EXISTS published;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
