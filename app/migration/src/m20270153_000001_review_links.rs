use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Client review links (decision 0032): a link a team shares with a client who has no account.
// Only the SHA-256 of the 256-bit token is kept. A link names its posts (`review_items`) and
// the client's answers are an append-only log (`review_decisions`) with the link and a
// fingerprint of the post as the client saw it, so an answer to a post that was edited since no
// longer counts. Nothing here is written to `posts`. Additive: three new tables, nothing old is
// touched, and the old brain ignores them while it still runs during a deploy.
const UP: &str = r#"CREATE TABLE review_links (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  token_hash text NOT NULL UNIQUE,
  name text NOT NULL,
  created_by uuid REFERENCES users (id) ON DELETE SET NULL,
  expires_at timestamptz NOT NULL,
  revoked_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX review_links_team_idx ON review_links (team_id, created_at DESC);
CREATE TABLE review_items (
  id uuid PRIMARY KEY,
  link_id uuid NOT NULL REFERENCES review_links (id) ON DELETE CASCADE,
  post_id uuid NOT NULL REFERENCES posts (id) ON DELETE CASCADE,
  UNIQUE (link_id, post_id));
CREATE INDEX review_items_post_idx ON review_items (post_id);
CREATE TABLE review_decisions (
  id uuid PRIMARY KEY,
  link_id uuid NOT NULL REFERENCES review_links (id) ON DELETE CASCADE,
  item_id uuid NOT NULL REFERENCES review_items (id) ON DELETE CASCADE,
  post_id uuid NOT NULL REFERENCES posts (id) ON DELETE CASCADE,
  decision text NOT NULL CHECK (decision IN ('approved', 'changes')),
  comment text CHECK (char_length(comment) <= 1000),
  seen text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now());
CREATE INDEX review_decisions_item_idx ON review_decisions (item_id, created_at DESC);
CREATE INDEX review_decisions_post_idx ON review_decisions (post_id, created_at DESC);"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS review_decisions; DROP TABLE IF EXISTS review_items; \
                   DROP TABLE IF EXISTS review_links;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
