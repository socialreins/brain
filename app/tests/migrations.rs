//! The migrations (decision 0051, stage 6): every file of `database/migrations` runs once, in
//! name order, on a database of its own, and a database the first runner (SeaORM) built is taken
//! over by name without running or changing anything. Needs `DATABASE_URL`, and a user that can
//! create databases, like the request tests.
use app::config::Config;
use app::connect;
use app::database::migrations::names;
use app::database::{
    connect as open, ConnectionTrait, DatabaseConnection, DbBackend, Settings, Statement,
};
use uuid::Uuid;

async fn pool(url: &str) -> DatabaseConnection {
    open(Settings {
        url,
        max_connections: 2,
        statement_timeout: 0,
        idle_in_transaction_timeout: 0,
    })
    .await
    .expect("a connection")
}

async fn strings(db: &DatabaseConnection, sql: &str) -> Vec<String> {
    db.query_all_raw(Statement::from_string(DbBackend::Postgres, sql))
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.try_get("", "v").unwrap())
        .collect()
}

/// A new database, `drop`ped by the test, and a config that points at it.
async fn new_database(admin: &DatabaseConnection) -> (Config, String) {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let (server, _) = config.database_url.rsplit_once('/').unwrap();
    let name = format!("migrations_{}", Uuid::now_v7().simple());
    admin
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    config.database_url = format!("{server}/{name}");
    (config, name)
}

#[test]
fn the_names_sort_in_the_order_they_were_written() {
    let names = names();
    assert!(names.len() >= 160, "{}", names.len());
    assert_eq!(names[0], "m20261026_000001_waitlist_signups");
    assert!(names.windows(2).all(|w| w[0] < w[1]), "no name twice");
    assert!(names.iter().all(|n| n.starts_with('m') && n.len() > 18));
}

#[tokio::test]
async fn a_new_database_runs_every_migration_once() {
    let config = Config::from_env().expect("test config");
    let admin = pool(&config.database_url).await;
    let (config, name) = new_database(&admin).await;

    let db = connect(&config).await.expect("migrates");
    let ran = strings(
        &db,
        "SELECT migration AS v FROM migrations ORDER BY migration COLLATE \"C\"",
    )
    .await;
    assert_eq!(ran, names());
    let batches = strings(&db, "SELECT DISTINCT batch::text AS v FROM migrations").await;
    assert_eq!(batches, ["1"], "one run, one batch");
    // The table the first runner kept is not made any more.
    let old = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT to_regclass('seaql_migrations') IS NULL AS gone",
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(old.try_get::<bool>("", "gone").unwrap());

    // A second boot has nothing to run.
    drop(db);
    let db = connect(&config).await.expect("migrates again");
    let batches = strings(&db, "SELECT DISTINCT batch::text AS v FROM migrations").await;
    assert_eq!(batches, ["1"]);
    drop(db);
    admin
        .execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_database_of_the_first_runner_is_taken_over_by_name() {
    let config = Config::from_env().expect("test config");
    let admin = pool(&config.database_url).await;
    let (config, name) = new_database(&admin).await;

    // Build it, then make it look as the first runner left it: its table of names, none of ours.
    let db = connect(&config).await.expect("migrates");
    db.execute_unprepared(
        "CREATE TABLE seaql_migrations (version varchar PRIMARY KEY, applied_at bigint NOT NULL); \
         INSERT INTO seaql_migrations SELECT migration, 0 FROM migrations; \
         DROP TABLE migrations; \
         INSERT INTO teams (id, name, code) VALUES ('00000000-0000-0000-0000-0000000000a1', 'kept', 'aaaaa2')",
    )
    .await
    .unwrap();
    drop(db);

    let db = connect(&config).await.expect("takes over");
    let ran = strings(
        &db,
        "SELECT migration AS v FROM migrations ORDER BY migration COLLATE \"C\"",
    )
    .await;
    assert_eq!(ran, names(), "every name, none run again");
    let batches = strings(&db, "SELECT DISTINCT batch::text AS v FROM migrations").await;
    assert_eq!(batches, ["1"]);
    let teams = strings(&db, "SELECT name AS v FROM teams").await;
    assert_eq!(teams, ["kept"], "no data changed");
    let old = strings(&db, "SELECT count(*)::text AS v FROM seaql_migrations").await;
    assert_eq!(
        old,
        [names().len().to_string()],
        "the old table stays, unread"
    );
    drop(db);
    admin
        .execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
}
