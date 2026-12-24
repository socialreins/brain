use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// The app LinkedIn approves for Company Pages is one of its own (`provider_apps::NETWORKS`), so it
// is saved beside the LinkedIn app for profiles. A wider check: every row there is stays valid.
const UP: &str = "ALTER TABLE provider_apps DROP CONSTRAINT provider_apps_provider_check;
ALTER TABLE provider_apps ADD CONSTRAINT provider_apps_provider_check
    CHECK (provider IN ('meta', 'threads', 'linkedin', 'linkedin-pages', 'x', 'tiktok', 'pinterest', 'google'));";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
