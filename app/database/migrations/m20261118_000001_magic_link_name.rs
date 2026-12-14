use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let sql = "ALTER TABLE magic_links ADD COLUMN name text;";
    tx.execute_unprepared(sql).await.map(|_| ())
}
