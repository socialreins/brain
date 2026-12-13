pub mod account_archive;
pub mod admins;
pub mod ai;
pub mod automation_effects;
pub mod automation_misses;
pub mod automations;
pub mod billing;
pub mod bluesky_actions;
pub mod bootstrap;
mod bridge;
pub mod broadcasts;
pub mod chat;
pub mod config;
pub mod connectors;
pub mod controllers;
pub mod dry_run;
pub mod error_tracking;
pub mod expiry;
pub mod feeds;
pub mod http;
pub mod inbox;
pub mod inbox_mail;
pub mod linkedin_inbox;
pub mod mail;
pub mod mcp;
pub mod media;
pub mod meta_avatars;
pub mod meta_inbox;
pub mod meta_rules;
pub mod metrics;
pub mod models;
mod moved;
pub mod newsletters;
pub mod operator_digest;
pub mod pictures;
pub mod playlists;
pub mod post_events;
pub mod post_mail;
pub mod provider_apps;
pub mod publish;
pub mod rate_limit;
pub mod repeat;
pub mod reply_jobs;
pub mod reply_learning;
pub mod reply_rules;
pub mod routes;
pub mod scheduler;
pub mod server;
pub mod settings;
pub mod short_links;
pub mod state;
pub mod stripe;
pub mod stripe_check;
pub mod task_mail;
pub mod telegram_inbox;
pub mod threads_inbox;
pub mod turnstile;
pub mod unknown_outcome;
pub mod utm;
pub mod webhooks;
pub mod x_automation;
pub mod x_credit_sweep;
pub mod x_inbox;
pub mod youtube_inbox;

use migration::{Migrator, MigratorTrait};
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbErr, TransactionTrait,
};
use std::time::Duration;

/// Any fixed number: every brain process asks Postgres for this same advisory lock.
const MIGRATION_LOCK: i64 = 0x736f_6369_616c; // "social"

/// Longest a request, or a tick that needs a second connection, waits for a free one.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// Longest a migration waits for a table lock. A migration that cannot take its lock this
/// soon fails the boot instead of queueing every writer behind it for as long as it runs. A
/// migration that wants a shorter wait says so with `SET LOCAL lock_timeout`.
const MIGRATION_LOCK_TIMEOUT: Duration = Duration::from_secs(15);

/// The pool migrations run on: 3 connections of its own, closed before the app pool opens. It
/// has no statement or idle timeout (a migration may rightly take long on a big table), only
/// `MIGRATION_LOCK_TIMEOUT`.
pub async fn migrating_pool(config: &config::Config) -> Result<DatabaseConnection, DbErr> {
    // One short string for the life of the process, which `execute` wants to borrow for good.
    let set: &'static str = Box::leak(
        format!("SET lock_timeout = {}", MIGRATION_LOCK_TIMEOUT.as_millis()).into_boxed_str(),
    );
    let mut options = ConnectOptions::new(&config.database_url);
    options
        .max_connections(3)
        .connect_timeout(Duration::from_secs(10))
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .map_sqlx_postgres_pool_opts(move |pool| {
            pool.after_connect(move |conn, _| {
                Box::pin(async move {
                    use sea_orm::sqlx::Executor;
                    conn.execute(set).await.map(|_| ())
                })
            })
        });
    Database::connect(options).await
}

/// Connects to `DATABASE_URL` and applies pending migrations.
///
/// Two processes starting together would both try to create the migrations table, and one
/// would die with Postgres 42710. So one waits: the lock lives in a transaction on its own
/// connection, held while the migrations run on the pool, and Postgres frees it on commit or
/// if this process dies.
pub async fn connect(config: &config::Config) -> Result<DatabaseConnection, DbErr> {
    let migrating = migrating_pool(config).await?;
    let lock = migrating.begin().await?;
    // The wait for another instance's migrations is however long they take: the table lock
    // timeout is for a migration's own locks, not this one.
    lock.execute_unprepared("SET LOCAL lock_timeout = 0")
        .await?;
    lock.execute_unprepared(&format!("SELECT pg_advisory_xact_lock({MIGRATION_LOCK})"))
        .await?;
    Migrator::up(&migrating, None).await?;
    lock.commit().await?;
    migrating.close().await?;
    let mut options = ConnectOptions::new(&config.database_url);
    // One short string for the life of the process, which `execute` wants to borrow for good.
    let set: &'static str = Box::leak(
        format!(
            "SET statement_timeout = {}; SET idle_in_transaction_session_timeout = {}",
            config.database_statement_timeout * 1000,
            config.database_idle_in_transaction_timeout * 1000
        )
        .into_boxed_str(),
    );
    options
        .max_connections(config.database_max_connections)
        .connect_timeout(Duration::from_secs(10))
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .map_sqlx_postgres_pool_opts(move |pool| {
            pool.after_connect(move |conn, _| {
                Box::pin(async move {
                    use sea_orm::sqlx::Executor;
                    conn.execute(set).await.map(|_| ())
                })
            })
        });
    Database::connect(options).await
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
    moved::all()
}
