//! The Laravel connection (`config::database`, decision 0051): the same database as the old
//! pool with the same session settings, a pool of its own size, and a model reading through it.
//! Needs `DATABASE_URL` like the request tests.
use app::{bootstrap, config::Config, connect_when_ready, state::AppState};
use laravel::db;
use serial_test::serial;
use std::time::Duration;

async fn booted(config: &Config) -> laravel::Application {
    let pool = connect_when_ready(config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let state = AppState::new(pool, config);
    let app = bootstrap::configure(state, config).create();
    app.boot().await.expect("laravel boots");
    app
}

async fn show(app: &laravel::Application, setting: &'static str) -> String {
    app.scope(async || {
        let row = db::query!("SELECT current_setting({setting}) AS value")
            .select_one()
            .await
            .expect("query")
            .expect("a row");
        row.try_get::<String>("value").expect("text")
    })
    .await
}

#[tokio::test]
#[serial]
async fn the_connection_has_the_old_pools_defaults() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let app = booted(&config).await;
    assert_eq!(show(&app, "statement_timeout").await, "5min");
    assert_eq!(
        show(&app, "idle_in_transaction_session_timeout").await,
        "30min"
    );
}

#[tokio::test]
#[serial]
async fn the_connection_follows_brains_timeouts_and_zero_is_none() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.database_statement_timeout = 0;
    config.database_idle_in_transaction_timeout = 45;
    let app = booted(&config).await;
    assert_eq!(show(&app, "statement_timeout").await, "0");
    assert_eq!(
        show(&app, "idle_in_transaction_session_timeout").await,
        "45s"
    );
}

#[tokio::test]
#[serial]
async fn a_long_statement_is_cut_like_on_the_old_pool() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.database_statement_timeout = 5;
    let app = booted(&config).await;
    let slow = app
        .scope(async || db::query!("SELECT pg_sleep(8)").select().await)
        .await;
    let why = format!("{:?}", slow.expect_err("cut after five seconds"));
    assert!(why.contains("statement timeout"), "{why}");
}

#[tokio::test]
#[serial]
async fn the_pool_is_as_big_as_db_max_connections() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.laravel_max_connections = 2;
    let app = booted(&config).await;
    let open = app
        .scope(async || {
            // Three sessions asked at once, two connections: the third waits for one of them.
            let hold =
                |n: u32| async move { db::query!("SELECT pg_sleep(1), {n} AS n").select().await };
            let started = std::time::Instant::now();
            let (a, b, c) = tokio::join!(hold(1), hold(2), hold(3));
            (a.is_ok() && b.is_ok() && c.is_ok(), started.elapsed())
        })
        .await;
    assert!(open.0);
    assert!(open.1 >= Duration::from_millis(1900), "{:?}", open.1);
}

#[tokio::test]
#[serial]
async fn the_environment_checks_the_pool_size() {
    // `DB_MAX_CONNECTIONS` is the framework's own variable; brain says what it accepts.
    std::env::set_var("DB_MAX_CONNECTIONS", "0");
    let bad = Config::from_env();
    std::env::remove_var("DB_MAX_CONNECTIONS");
    let Err(why) = bad else {
        panic!("0 connections is refused")
    };
    assert!(why.contains("DB_MAX_CONNECTIONS"), "{why}");
    assert_eq!(
        Config::from_env().expect("config").laravel_max_connections,
        5
    );
}

#[tokio::test]
#[serial]
async fn a_spawned_task_keeps_the_context_so_the_connection_works_in_it() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let app = booted(&config).await;
    let seen = app
        .scope(async || {
            // A plain `tokio::spawn` has no context and the helper panics; `http::task::spawn`
            // carries it.
            app::http::task::spawn(async {
                db::query!("SELECT 1::int AS one")
                    .select_one()
                    .await
                    .expect("query")
                    .expect("a row")
                    .try_get::<i32>("one")
                    .expect("int")
            })
            .await
            .expect("task")
        })
        .await;
    assert_eq!(seen, 1);
}
