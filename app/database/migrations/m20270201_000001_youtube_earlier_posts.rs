use laravel::db::Transaction;

use crate::database::migrations::{Unprepared as _, RELEASE_EARLIER_YOUTUBE};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(RELEASE_EARLIER_YOUTUBE)
        .await
        .map(|_| ())
}
