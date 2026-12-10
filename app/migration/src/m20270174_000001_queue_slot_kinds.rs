use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// A queue slot is primary or secondary. `slots` keeps every slot as before; `secondary` lists the
// minutes of the week of the ones that are secondary, so a queue saved before this has only
// primary slots and nothing changes for it.
const UP: &str =
    "ALTER TABLE queue_schedules ADD COLUMN secondary jsonb NOT NULL DEFAULT '[]'::jsonb;";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE queue_schedules DROP COLUMN IF EXISTS secondary;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
