use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Link in bio: one public page per set (`/l/<handle>`) and its buttons. `clicks` is a plain
// counter, bumped by the redirect: no visitor, address or time is kept. Buttons have no unique
// position, so a reorder is one update each. A handle a page gives up (renamed, deleted, or its
// set or team purged: triggers, so no path forgets) goes into `bio_handle_history`: for the
// window of a team slug no other team may take it, and a rename redirects. No foreign key, so a
// deleted team's handles are held too. Additive (three new tables, one function).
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
CREATE INDEX bio_links_page_idx ON bio_links (page_id, position);
CREATE TABLE bio_handle_history (
  handle text NOT NULL,
  team_id uuid NOT NULL,
  moved_to text,
  released_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX bio_handle_history_idx ON bio_handle_history (handle, released_at DESC);
CREATE FUNCTION bio_handle_released() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    INSERT INTO bio_handle_history (handle, team_id) VALUES (OLD.handle, OLD.team_id);
    RETURN OLD;
  END IF;
  INSERT INTO bio_handle_history (handle, team_id, moved_to) VALUES (OLD.handle, OLD.team_id, NEW.handle);
  RETURN NEW;
END $$;
CREATE TRIGGER bio_pages_deleted AFTER DELETE ON bio_pages
  FOR EACH ROW EXECUTE FUNCTION bio_handle_released();
CREATE TRIGGER bio_pages_renamed AFTER UPDATE OF handle ON bio_pages
  FOR EACH ROW WHEN (OLD.handle IS DISTINCT FROM NEW.handle) EXECUTE FUNCTION bio_handle_released();"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS bio_links, bio_pages, bio_handle_history; \
                   DROP FUNCTION IF EXISTS bio_handle_released()";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
