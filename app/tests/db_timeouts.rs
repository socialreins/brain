//! The app pool's Postgres timeouts (`DATABASE_STATEMENT_TIMEOUT_SECONDS`,
//! `DATABASE_IDLE_IN_TRANSACTION_TIMEOUT_SECONDS`), its `jit = off` and the migration pool's fixed
//! lock timeout.
//! Needs `DATABASE_URL` like the request tests.
use std::time::Duration;

use app::database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait};
use app::{config::Config, connect};
use serial_test::serial;

async fn show(db: &impl ConnectionTrait, setting: &str) -> String {
    let stmt = Statement::from_string(DbBackend::Postgres, format!("SHOW {setting}"));
    let row = db.query_one_raw(stmt).await.unwrap().unwrap();
    row.try_get_by_index(0).unwrap()
}

#[tokio::test]
#[serial]
async fn the_defaults_are_five_minutes_and_half_an_hour() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    assert_eq!(config.database_statement_timeout, 300);
    assert_eq!(config.database_idle_in_transaction_timeout, 1800);
    let db = connect(&config).await.expect("database reachable");
    assert_eq!(show(&db, "statement_timeout").await, "5min");
    assert_eq!(
        show(&db, "idle_in_transaction_session_timeout").await,
        "30min"
    );
}

#[tokio::test]
#[serial]
async fn zero_turns_a_timeout_off() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.database_statement_timeout = 0;
    config.database_idle_in_transaction_timeout = 0;
    let db = connect(&config).await.expect("database reachable");
    assert_eq!(show(&db, "statement_timeout").await, "0");
    assert_eq!(show(&db, "idle_in_transaction_session_timeout").await, "0");
}

#[tokio::test]
#[serial]
async fn a_long_statement_and_a_forgotten_transaction_are_cut() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.database_statement_timeout = 1;
    config.database_idle_in_transaction_timeout = 1;
    let db = connect(&config).await.expect("database reachable");
    // Migrations already ran on their own connections: the pool is usable with the timeouts.
    let slow = db.execute_unprepared("SELECT pg_sleep(3)").await;
    let why = slow.expect_err("cut after a second").to_string();
    assert!(why.contains("statement timeout"), "{why}");
    // A transaction left idle (a lock held while a round works elsewhere) loses its session.
    let txn = db.begin().await.unwrap();
    txn.execute_unprepared("SELECT 1").await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(txn.execute_unprepared("SELECT 1").await.is_err());
    drop(txn);
    // The pool drops the dead connection and goes on.
    db.execute_unprepared("SELECT 1")
        .await
        .expect("answers on a new connection");
}

/// A statement whose connection died is run once more on a new one, so a Postgres restart is not an
/// error for whoever asked. Inside a transaction it is an error: what ran before it is gone.
#[tokio::test]
#[serial]
async fn a_dropped_connection_costs_a_statement_nothing_and_a_transaction_everything() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let other = connect(&config).await.expect("database reachable");
    config.database_max_connections = 1;
    let db = connect(&config).await.expect("database reachable");
    let bucket = format!("dropped-{}", uuid::Uuid::now_v7());
    let hit = format!("INSERT INTO rate_limit_hits (bucket) VALUES ('{bucket}')");

    kill(&other, pid(&db).await).await;
    let done = db.execute_unprepared(&hit).await.expect("run once more");
    assert_eq!(done.rows_affected(), 1);

    let txn = db.begin().await.unwrap();
    txn.execute_unprepared(&hit).await.unwrap();
    kill(&other, pid(&txn).await).await;
    assert!(txn.execute_unprepared(&hit).await.is_err());
    drop(txn);

    let count = format!("SELECT count(*) FROM rate_limit_hits WHERE bucket = '{bucket}'");
    let row = other
        .query_one_raw(Statement::from_string(DbBackend::Postgres, count))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.try_get_by_index::<i64>(0).unwrap(), 1);
}

async fn pid(db: &impl ConnectionTrait) -> i32 {
    let stmt = Statement::from_string(DbBackend::Postgres, "SELECT pg_backend_pid()");
    let row = db.query_one_raw(stmt).await.unwrap().unwrap();
    row.try_get_by_index(0).unwrap()
}

/// Ends a session of the pool, and waits until Postgres has let it go.
async fn kill(db: &DatabaseConnection, pid: i32) {
    let end = format!("SELECT pg_terminate_backend({pid}, 5000)");
    let stmt = Statement::from_string(DbBackend::Postgres, end);
    let row = db.query_one_raw(stmt).await.unwrap().unwrap();
    assert!(row.try_get_by_index::<bool>(0).unwrap(), "session ended");
}

/// Postgres compiles a statement it guesses to be expensive, which costs brain's short reads more
/// than it saves: the app pool turns that off on each of its connections.
#[tokio::test]
#[serial]
async fn every_connection_of_the_app_pool_runs_without_jit() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.database_max_connections = 2;
    let db = connect(&config).await.expect("database reachable");
    let (a, b) = (db.begin().await.unwrap(), db.begin().await.unwrap());
    assert_ne!(pid(&a).await, pid(&b).await, "two connections");
    assert_eq!(
        (show(&a, "jit").await, show(&b, "jit").await),
        ("off".into(), "off".into())
    );
}

/// A migration that cannot take its table lock fails the boot instead of queueing every writer
/// behind it: the pool migrations run on carries the fixed 15 second timeout.
#[tokio::test]
#[serial]
async fn migrations_time_out_on_a_table_lock() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let db = app::migrating_pool(&config)
        .await
        .expect("database reachable");
    assert_eq!(show(&db, "lock_timeout").await, "15s");
    db.close().await.unwrap();
}
