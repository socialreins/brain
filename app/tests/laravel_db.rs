//! The Laravel connection (`config::database`): the same database as the old
//! pool with the same session settings, a pool of its own size, and a model reading through it.
//! Needs `DATABASE_URL` like the request tests.
#[path = "support/sql.rs"]
mod sql;
use app::database::{ConnectionTrait, DatabaseConnection, TransactionTrait};
use app::{bootstrap, config::Config, connect_when_ready, state::AppState};
use axum_test::TestServer;
use futures_util::future::join_all;
use laravel::db;
use serial_test::serial;
use socialreins_core::token;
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
    assert_eq!(show(&app, "jit").await, "off");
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

/// A new account signed in by link: its session cookie and the code of the team it owns.
async fn signed_in(s: &TestServer, db: &DatabaseConnection) -> (String, String) {
    let email = format!("{}@example.com", uuid::Uuid::now_v7().simple());
    let secret = token::new();
    sql::magic_link(db, &secret, &email, None, 15 * 60).await;
    let b = token::new().into_bytes();
    let res = s
        .post("/auth/magic")
        .add_header("origin", "http://localhost:8080")
        .add_header("x-forwarded-for", format!("10.{}.{}.{}", b[0], b[1], b[2]))
        .form(&[("token", secret.as_str())])
        .await;
    let cookie = res.header("set-cookie").to_str().unwrap().to_owned();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let team = s.get("/v1/team").add_header("cookie", &*cookie).await;
    let code = team.json::<serde_json::Value>()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    (cookie, code)
}

/// One team's writes that wait for its row (a slow delete holds it) used to take every connection
/// of the small pool, and each request of every other team failed after five seconds. Its waiting
/// posts must not take the larger pool either, which sign-in reads through.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn writes_stuck_in_one_team_leave_the_other_teams_alone() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.laravel_max_connections = 2;
    config.database_max_connections = 5;
    let pool = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let app = bootstrap::front(AppState::new(pool.clone(), &config), &config)
        .await
        .expect("router");
    let s = TestServer::new(app);
    let (stuck, code) = signed_in(&s, &pool).await;
    let (other, _) = signed_in(&s, &pool).await;

    let sets = s.get("/v1/social-sets").add_header("cookie", &*stuck).await;
    let set = sets.json::<serde_json::Value>()[0]["id"].clone();

    let held = pool.begin().await.unwrap();
    let lock = format!("SELECT 1 FROM teams WHERE code = '{code}' FOR UPDATE");
    held.execute_unprepared(&lock).await.unwrap();
    let writes = join_all((0..10).map(|n| {
        let (path, body) = if n % 2 == 0 {
            let post =
                serde_json::json!({"social_set_id": set, "platform": "bluesky", "body": "Hi"});
            ("/v1/posts", post)
        } else {
            (
                "/v1/social-sets",
                serde_json::json!({"name": format!("Set {n}")}),
            )
        };
        let write = s
            .post(path)
            .add_header("origin", "http://localhost:3000")
            .add_header("cookie", &*stuck)
            .json(&body);
        async move { write.await.status_code().as_u16() }
    }));
    let others = async {
        // The writes are waiting by now.
        tokio::time::sleep(Duration::from_millis(500)).await;
        for path in ["/auth/me", "/v1/social-sets", "/v1/team/members"] {
            let read = async { s.get(path).add_header("cookie", &*other).await };
            let read = tokio::time::timeout(Duration::from_secs(3), read).await;
            assert_eq!(read.expect(path).status_code(), 200, "{path}");
        }
        held.commit().await.unwrap();
    };
    let (writes, ()) = tokio::join!(writes, others);
    // Nothing the stuck team sent is lost: each write goes through once the row is free.
    assert_eq!(writes, [201; 10]);
}

/// Background work can hold every connection of the larger pool (each automation action keeps one
/// during its call to the network). Sign-in then reads through the framework's pool.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_larger_pool_with_nothing_left_does_not_stop_sign_in() {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.database_max_connections = 2;
    let pool = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let app = bootstrap::front(AppState::new(pool.clone(), &config), &config)
        .await
        .expect("router");
    let s = TestServer::new(app);
    let (cookie, code) = signed_in(&s, &pool).await;

    let _held = (pool.begin().await.unwrap(), pool.begin().await.unwrap());
    // Not `/auth/me`: it also asks who is a site admin, on the larger pool while none is named.
    for path in ["/v1/team", "/v1/team/members"] {
        let read = s.get(path).add_header("cookie", &*cookie);
        let read = async { read.add_header("x-team", &*code).await };
        let read = tokio::time::timeout(Duration::from_secs(3), read).await;
        assert_eq!(read.expect(path).status_code(), 200, "{path}");
    }
}

/// The web app gives up after 10 seconds. A write still waiting for its team's turn then must not
/// be saved later, when the person has seen an error and tried again.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn a_write_that_waits_too_long_for_its_team_saves_nothing() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let pool = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let app = bootstrap::front(AppState::new(pool.clone(), &config), &config)
        .await
        .expect("router");
    let s = TestServer::new(app);
    let (cookie, code) = signed_in(&s, &pool).await;
    let list = async |path: &str| {
        let res = s.get(path).add_header("cookie", &*cookie).await;
        res.json::<serde_json::Value>()
    };
    let set = list("/v1/social-sets").await[0]["id"].clone();
    let write = async |path: &str, body: serde_json::Value| {
        let post = s.post(path).add_header("origin", "http://localhost:3000");
        let res = post.add_header("cookie", &*cookie).json(&body).await;
        res.status_code().as_u16()
    };
    let new_set = |name: &str| write("/v1/social-sets", serde_json::json!({"name": name}));
    let post = serde_json::json!({"social_set_id": set, "platform": "bluesky", "body": "Late"});

    let held = pool.begin().await.unwrap();
    let lock = format!("SELECT 1 FROM teams WHERE code = '{code}' FOR UPDATE");
    held.execute_unprepared(&lock).await.unwrap();
    let late = async {
        // The first write has the turn by now and waits for the row.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let both = async { tokio::join!(new_set("Late"), write("/v1/posts", post.clone())) };
        let answers = tokio::time::timeout(Duration::from_millis(9500), both).await;
        held.commit().await.unwrap();
        answers.expect("an answer before the web app gives up")
    };
    let (first, late) = tokio::join!(new_set("First"), late);
    assert_eq!((first, late), (201, (500, 500)));

    // The row is free now: what was refused stays unsaved, and the next write goes through.
    assert_eq!(new_set("Next").await, 201);
    let sets = list("/v1/social-sets").await.to_string();
    assert!(sets.contains("First") && sets.contains("Next") && !sets.contains("Late"));
    assert!(!list("/v1/posts").await.to_string().contains("Late"));
    assert_eq!(write("/v1/posts", post).await, 201);
    assert!(list("/v1/posts").await.to_string().contains("Late"));
}
