use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Short links with click counts (decision 0038 in ArchBoss; `short_links.rs`). The team's
// switch is off for every team there already, and a post's own setting is null (off) for every
// post there already, so nothing publishes differently until a team turns it on and makes a new
// post. `short_links` holds one code per post and link (a post is one network's, so that is per
// network; the md5 keeps a long link inside an index row). `short_link_clicks` is a count per
// link and UTC day and nothing else: no address, agent, cookie or visitor id is stored anywhere.
// A link goes with its post or team (cascade), and the trigger keeps its bare code in
// `short_link_tombstones`, so the redirect can answer "gone" instead of "never existed" and a
// code is never handed out twice. Additive (two columns, three tables, one function): the old
// brain reads and writes none of it, and both column changes are catalog only.
const UP: &str = r#"ALTER TABLE teams ADD COLUMN short_links boolean NOT NULL DEFAULT false;
ALTER TABLE posts ADD COLUMN short_links boolean;
CREATE TABLE short_links (
  id uuid PRIMARY KEY,
  code text NOT NULL UNIQUE,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  post_id uuid NOT NULL REFERENCES posts (id) ON DELETE CASCADE,
  platform text NOT NULL,
  url text NOT NULL,
  disabled_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now());
CREATE UNIQUE INDEX short_links_post_url_idx ON short_links (post_id, md5(url));
CREATE INDEX short_links_team_idx ON short_links (team_id);
CREATE TABLE short_link_clicks (
  link_id uuid NOT NULL REFERENCES short_links (id) ON DELETE CASCADE,
  day date NOT NULL,
  clicks bigint NOT NULL DEFAULT 0,
  PRIMARY KEY (link_id, day));
CREATE TABLE short_link_tombstones (
  code text PRIMARY KEY,
  deleted_at timestamptz NOT NULL DEFAULT now());
CREATE FUNCTION short_link_deleted() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO short_link_tombstones (code) VALUES (OLD.code) ON CONFLICT DO NOTHING;
  RETURN OLD;
END $$;
CREATE TRIGGER short_links_deleted AFTER DELETE ON short_links
  FOR EACH ROW EXECUTE FUNCTION short_link_deleted();"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS short_link_clicks, short_links, short_link_tombstones; \
                   DROP FUNCTION IF EXISTS short_link_deleted(); \
                   ALTER TABLE posts DROP COLUMN IF EXISTS short_links; \
                   ALTER TABLE teams DROP COLUMN IF EXISTS short_links;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
