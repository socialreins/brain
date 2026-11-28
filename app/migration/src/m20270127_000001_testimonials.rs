use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A comment or mention turned into a testimonial a team can reuse as content. The text and the
// author are copied at creation, so a purged inbox item never empties the testimonial: the link
// to the item goes null with it. One testimonial per item (the partial unique index), and
// `permission` records whether the person agreed to it being published elsewhere.
const UP: &str = "CREATE TABLE testimonials (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    team_id uuid NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    inbox_item_id uuid REFERENCES inbox_items(id) ON DELETE SET NULL,
    contact_id uuid REFERENCES contacts(id) ON DELETE SET NULL,
    text text NOT NULL,
    author_name text,
    author_handle text,
    platform text,
    source_url text,
    permission text NOT NULL DEFAULT 'not_asked'
        CHECK (permission IN ('not_asked', 'granted', 'declined')),
    note text,
    created_by uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX testimonials_team_created ON testimonials (team_id, created_at DESC, id DESC);
CREATE UNIQUE INDEX testimonials_one_per_item
    ON testimonials (team_id, inbox_item_id) WHERE inbox_item_id IS NOT NULL;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS testimonials;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
