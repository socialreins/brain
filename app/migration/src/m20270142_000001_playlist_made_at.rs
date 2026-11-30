use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// When a list's playlist was made on the network (or found again after a lost answer). YouTube
// can answer "playlist not found" for a playlist it has only just made, so one made less than
// 30 minutes ago is never taken as deleted (`playlists::gone`). `started_at` is the first
// attempt, which can be long before. Null for the rows there already: they are not new.
const UP: &str = "ALTER TABLE list_playlists ADD COLUMN made_at timestamptz;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE list_playlists DROP COLUMN IF EXISTS made_at;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
