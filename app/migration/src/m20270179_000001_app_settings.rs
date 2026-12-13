use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The server settings an admin saves from the admin console instead of setting environment
// variables (`app/src/settings.rs` lists them). A secret is sealed with `ENCRYPTION_KEY` like
// the account tokens (`sealed`), anything else is stored as it is (`value`): exactly one of the
// two is set. Additive only: the old brain ignores the table.
const UP: &str = r#"
CREATE TABLE app_settings (
  key text PRIMARY KEY,
  value text,
  sealed bytea,
  updated_at timestamptz NOT NULL DEFAULT now(),
  updated_by uuid REFERENCES users (id) ON DELETE SET NULL,
  CHECK ((value IS NULL) <> (sealed IS NULL)));"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS app_settings;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
