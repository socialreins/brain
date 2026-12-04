use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Post labels (decision 0030): a team's own list of names with a colour, and the links that put
// them on posts. The links are a table of their own, so adding, changing or deleting a label never
// writes to `posts`. A link carries its team and points at the label by (id, team_id), so a link
// can never name another team's label. That the link's team is the post's team is kept by the
// code that makes links (`labels::attach` and `labels::copy`); no constraint on `posts` checks
// it. Additive: two new tables, nothing old is touched, and the
// old brain ignores them while it still runs during a deploy.
const UP: &str = r#"CREATE TABLE labels (
  id uuid PRIMARY KEY,
  team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
  name text NOT NULL,
  color text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (id, team_id));
CREATE UNIQUE INDEX labels_team_name_idx ON labels (team_id, lower(name));
CREATE TABLE post_labels (
  post_id uuid NOT NULL REFERENCES posts (id) ON DELETE CASCADE,
  label_id uuid NOT NULL,
  team_id uuid NOT NULL,
  PRIMARY KEY (post_id, label_id),
  FOREIGN KEY (label_id, team_id) REFERENCES labels (id, team_id) ON DELETE CASCADE);
CREATE INDEX post_labels_label_idx ON post_labels (label_id);"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS post_labels; DROP TABLE IF EXISTS labels;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
