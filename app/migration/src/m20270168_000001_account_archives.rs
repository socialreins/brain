use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// What a disconnect keeps for 30 days (decision 0041 in ArchBoss): a snapshot of the account's
// inbox history (contacts, items and what hangs off them), found again when the same account
// (provider and the network's own id) is connected to the same team. `account_archive_rows`
// holds one JSON snapshot per table. Both go with the team, and with the 30 days.
//
// Additive only: two tables the old brain never reads.
const UP: &str = "CREATE TABLE IF NOT EXISTS account_archives (
    id uuid PRIMARY KEY,
    team_id uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
    provider text NOT NULL,
    external_id text NOT NULL,
    handle text,
    archived_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    UNIQUE (team_id, provider, external_id)
);
CREATE INDEX IF NOT EXISTS account_archives_expiry_idx ON account_archives (expires_at);
CREATE TABLE IF NOT EXISTS account_archive_rows (
    archive_id uuid NOT NULL REFERENCES account_archives (id) ON DELETE CASCADE,
    tbl text NOT NULL,
    rows jsonb NOT NULL,
    PRIMARY KEY (archive_id, tbl)
);";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql =
            "DROP TABLE IF EXISTS account_archive_rows; DROP TABLE IF EXISTS account_archives;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
