use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let sql = "ALTER TABLE oauth_states ADD COLUMN login_only boolean NOT NULL DEFAULT false;";
    tx.execute_unprepared(sql).await.map(|_| ())
}
