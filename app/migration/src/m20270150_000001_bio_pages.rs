use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Link in bio: one public page per set (`/l/<handle>`) and its buttons. `clicks` is a plain
// counter, bumped by the redirect: no visitor, address or time is kept. Buttons have no unique
// position, so a reorder is one update each. Additive (two new tables).
const UP: &str = r#"CREATE TABLE bio_pages (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  social_set_id uuid NOT NULL UNIQUE REFERENCES social_sets (id) ON DELETE CASCADE,
  handle text NOT NULL UNIQUE CHECK (handle = lower(handle)),
  title text NOT NULL,
  bio text NOT NULL DEFAULT '',
  avatar_url text,
  enabled boolean NOT NULL DEFAULT false,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX bio_pages_team_idx ON bio_pages (team_id);
CREATE TABLE bio_links (
  id uuid PRIMARY KEY,
  page_id uuid NOT NULL REFERENCES bio_pages (id) ON DELETE CASCADE,
  position integer NOT NULL,
  label text NOT NULL,
  url text NOT NULL,
  image_url text,
  enabled boolean NOT NULL DEFAULT true,
  clicks bigint NOT NULL DEFAULT 0,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX bio_links_page_idx ON bio_links (page_id, position);"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS bio_links, bio_pages";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
