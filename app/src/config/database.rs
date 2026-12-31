//! The Laravel connection to Postgres: the one models and `db::query!` use. It
//! reads the same `DATABASE_URL` as the old pool and gives its connections the same session
//! settings and the same five seconds to get one. Its own pool is small (`DB_MAX_CONNECTIONS`,
//! default 5): tables move from the old pool to it one at a time.
use laravel::config::database::Database;
use laravel::config::{self, Env};
use laravel::db::AssertSqlSafe;
use laravel::time::ToSpan;

/// What the old pool is given (`DATABASE_STATEMENT_TIMEOUT_SECONDS`,
/// `DATABASE_IDLE_IN_TRANSACTION_TIMEOUT_SECONDS`, 0 is none), so a statement behaves the same
/// whichever pool runs it.
fn session(env: &Env) -> String {
    let statement: u64 = env.get("DATABASE_STATEMENT_TIMEOUT_SECONDS").unwrap_or(300);
    let idle: u64 = env
        .get("DATABASE_IDLE_IN_TRANSACTION_TIMEOUT_SECONDS")
        .unwrap_or(1800);
    crate::database::session(statement, idle)
}

#[config::section]
fn database(env: &Env) -> Database {
    let mut database = Database::from_env(env);
    let name = database.default.clone();
    if let Some(connection) = database.connections.remove(&name) {
        let connection = connection
            .acquire_timeout(5.seconds())
            .initialize(AssertSqlSafe(session(env)));
        database.add_connection(name.clone(), connection);
    }
    // The migrations' own connection: no statement or idle timeout, only a lock timeout (a migration
    // that cannot take its table lock that soon fails the boot instead of queueing every writer).
    // It is a copy that opens with the settings above, so the two timeouts are set back to none.
    if let Some(default) = database.connections.get(&name).cloned() {
        let migrations = default
            .acquire_timeout(5.seconds())
            .initialize(AssertSqlSafe(format!(
                "{}; SET lock_timeout = {}",
                crate::database::session(0, 0),
                crate::MIGRATION_LOCK_TIMEOUT.as_millis()
            )));
        database.add_connection(
            crate::database::migrations::CONNECTION.to_owned(),
            migrations,
        );
    }
    database
}
