pub mod bootstrap;
mod bridge;
pub mod config;
pub mod console;
pub mod database;
pub mod http;
pub mod jobs;
pub mod mail;
pub mod mcp;
pub mod models;
pub mod modules;
pub mod providers;
pub mod routes;
pub mod server;
pub mod services;
pub mod state;

use database::{ConnectionTrait, DatabaseConnection, DbErr, TransactionTrait};
use std::time::Duration;

/// Any fixed number: every brain process asks Postgres for this same advisory lock.
const MIGRATION_LOCK: i64 = 0x736f_6369_616c; // "social"

/// Longest a migration waits for a table lock. A migration that cannot take its lock this
/// soon fails the boot instead of queueing every writer behind it for as long as it runs. A
/// migration that wants a shorter wait says so with `SET LOCAL lock_timeout`.
pub(crate) const MIGRATION_LOCK_TIMEOUT: Duration = Duration::from_secs(15);

/// The pool migrations run on: 3 connections of its own, closed before the app pool opens. It
/// has no statement or idle timeout (a migration may rightly take long on a big table), only
/// `MIGRATION_LOCK_TIMEOUT`.
pub async fn migrating_pool(config: &config::Config) -> Result<DatabaseConnection, DbErr> {
    database::connect_migrating(&config.database_url, MIGRATION_LOCK_TIMEOUT.as_millis()).await
}

/// Connects to `DATABASE_URL` and applies pending migrations.
///
/// Two processes starting together would both try to create the migrations table, and one
/// would die with Postgres 42710. So one waits: the lock lives in a transaction on its own
/// connection, held while the migrations run on the pool, and Postgres frees it on commit or
/// if this process dies.
pub async fn connect(config: &config::Config) -> Result<DatabaseConnection, DbErr> {
    migrate(config).await?;
    database::connect(database::Settings {
        url: &config.database_url,
        max_connections: config.database_max_connections,
        statement_timeout: config.database_statement_timeout,
        idle_in_transaction_timeout: config.database_idle_in_transaction_timeout,
    })
    .await
}

async fn migrate(config: &config::Config) -> Result<(), DbErr> {
    let migrating = migrating_pool(config).await?;
    let lock = migrating.begin().await?;
    // The wait for another instance's migrations is however long they take: the table lock
    // timeout is for a migration's own locks, not this one.
    lock.execute_unprepared("SET LOCAL lock_timeout = 0")
        .await?;
    lock.execute_unprepared(&format!("SELECT pg_advisory_xact_lock({MIGRATION_LOCK})"))
        .await?;
    database::migrations::run(&config.database_url, &migrating).await?;
    lock.commit().await?;
    migrating.close().await?;
    Ok(())
}

/// `connect`, tried again every `retry` until it works or `wait` has passed: a Postgres that
/// restarts or fails over while brain starts costs a few seconds, not a restart loop. Whatever stops it for longer is
/// returned.
pub async fn connect_when_ready(
    config: &config::Config,
    wait: Duration,
    retry: Duration,
) -> Result<DatabaseConnection, DbErr> {
    let give_up = tokio::time::Instant::now() + wait;
    loop {
        let e = match connect(config).await {
            Ok(db) => return Ok(db),
            // sea-orm puts the whole URL in some errors, and it carries the password.
            Err(e) => e.to_string().replace(&config.database_url, "DATABASE_URL"),
        };
        if tokio::time::Instant::now() + retry >= give_up {
            return Err(DbErr::Custom(e));
        }
        tracing::warn!(error = %e, "database not ready, trying again");
        tokio::time::sleep(retry).await;
    }
}

/// Every (method, path) that Laravel answers, for the tests of the router.
pub fn moved_routes() -> Vec<(String, &'static str)> {
    routes::all()
}
