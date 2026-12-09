use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// The languages a team's AI replies may be in (decision 0040 in ArchBoss). `language` is the
// primary one (ISO 639-1 code of `automations::LANGUAGES`), the one a reply falls back to when
// the commenter wrote in a language that is not allowed; `extra_languages` the others. NULL on
// the team's row is English, the default. On a set's row NULL follows the team's languages, and
// a set that picks a primary language brings its own list.
//
// Additive only: two columns the old brain never reads.
const UP: &str = "ALTER TABLE ai_reply_layers \
    ADD COLUMN IF NOT EXISTS language text, \
    ADD COLUMN IF NOT EXISTS extra_languages jsonb NOT NULL DEFAULT '[]';";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection().execute_unprepared(UP).await.map(|_| ())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE ai_reply_layers DROP COLUMN IF EXISTS language, \
            DROP COLUMN IF EXISTS extra_languages;";
        m.get_connection().execute_unprepared(sql).await.map(|_| ())
    }
}
