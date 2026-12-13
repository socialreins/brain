use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The people a site admin named as admins in the admin console, besides `ADMIN_EMAILS` and
// `OWNER_EMAIL`. The email need not belong to a user yet: it may sign up and is an admin from
// then on. Additive only: the old brain ignores the table.
const UP: &str = r#"
CREATE TABLE site_admins (
  email text PRIMARY KEY,
  added_at timestamptz NOT NULL DEFAULT now(),
  added_by uuid REFERENCES users (id) ON DELETE SET NULL);"#;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE IF EXISTS site_admins;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
