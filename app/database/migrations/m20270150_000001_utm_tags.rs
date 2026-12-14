use laravel::db::Transaction;

use crate::database::migrations::Unprepared as _;
// UTM tags on a post's links (`socialreins_core::utm`): a team's template and a post's own, both
// null for none. Additive, so the old brain keeps running while the new one boots. A plain
// nullable column is a catalog change only: a CHECK would scan `posts` under a lock, and the
// code reads a value that is not an object as none anyway (`Template::stored`).
const UP: &str = "ALTER TABLE teams ADD COLUMN utm jsonb; \
    ALTER TABLE posts ADD COLUMN utm jsonb;";

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.execute_unprepared(UP).await.map(|_| ())
}
