//! The migrations: every file of `database/migrations` runs once, in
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

/// `waitlist_signups.invite_sent_at` is added to a database that already has approved signups:
/// each approved row is taken as invited at its approval (nobody can say whether the mail went
/// out), a signup still waiting stays empty, and a second boot changes nothing.
#[tokio::test]
async fn invite_sent_at_treats_existing_approved_signups_as_sent() {
    const NAME: &str = "m20270182_000001_waitlist_invite_sent";
    let config = Config::from_env().expect("test config");
    let admin = pool(&config.database_url).await;
    let (config, name) = new_database(&admin).await;

    // Build it, then put it back as it was before this migration, with signups of each kind.
    let db = connect(&config).await.expect("migrates");
    db.execute_unprepared(&format!(
        "ALTER TABLE waitlist_signups DROP COLUMN invite_sent_at; \
         DELETE FROM migrations WHERE migration = '{NAME}'; \
         INSERT INTO waitlist_signups (id, email, verified_at, approved_at) VALUES \
           ('00000000-0000-0000-0000-0000000000b1', 'old-approved@example.com', \
            '2026-11-01 10:00:00+00', '2026-11-02 10:00:00+00'), \
           ('00000000-0000-0000-0000-0000000000b2', 'waiting@example.com', \
            '2026-11-01 10:00:00+00', NULL), \
           ('00000000-0000-0000-0000-0000000000b3', 'unverified@example.com', NULL, NULL)"
    ))
    .await
    .unwrap();
    drop(db);

    let db = connect(&config).await.expect("migrates the rest");
    let rows = strings(
        &db,
        "SELECT email || ' ' || coalesce(to_char(invite_sent_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI'), 'none') AS v \
         FROM waitlist_signups ORDER BY email",
    )
    .await;
    assert_eq!(
        rows,
        [
            "old-approved@example.com 2026-11-02 10:00",
            "unverified@example.com none",
            "waiting@example.com none",
        ]
    );
    let column = strings(
        &db,
        "SELECT data_type || ' ' || is_nullable AS v FROM information_schema.columns \
         WHERE table_name = 'waitlist_signups' AND column_name = 'invite_sent_at'",
    )
    .await;
    assert_eq!(column, ["timestamp with time zone YES"]);

    // A second boot has nothing to run and leaves the times as they are.
    drop(db);
    let db = connect(&config).await.expect("migrates again");
    let again = strings(
        &db,
        "SELECT to_char(invite_sent_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI') AS v FROM waitlist_signups \
         WHERE email = 'old-approved@example.com'",
    )
    .await;
    assert_eq!(again, ["2026-11-02 10:00"]);
    drop(db);
    admin
        .execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
}

/// `waitlist_signups.invite_unsure_at` is added nullable: signups from before have no such time
/// (nobody can say whether an unanswered mail went out), and a second boot changes nothing.
#[tokio::test]
async fn invite_unsure_at_starts_empty_for_existing_signups() {
    const NAME: &str = "m20270183_000001_waitlist_invite_unsure";
    let config = Config::from_env().expect("test config");
    let admin = pool(&config.database_url).await;
    let (config, name) = new_database(&admin).await;

    // Build it, then put it back as it was before this migration, with signups of each kind.
    let db = connect(&config).await.expect("migrates");
    db.execute_unprepared(&format!(
        "ALTER TABLE waitlist_signups DROP COLUMN invite_unsure_at; \
         DELETE FROM migrations WHERE migration = '{NAME}'; \
         INSERT INTO waitlist_signups (id, email, verified_at, approved_at, invite_sent_at) VALUES \
           ('00000000-0000-0000-0000-0000000000c1', 'old-approved@example.com', \
            '2026-11-01 10:00:00+00', '2026-11-02 10:00:00+00', '2026-11-02 10:00:00+00'), \
           ('00000000-0000-0000-0000-0000000000c2', 'waiting@example.com', \
            '2026-11-01 10:00:00+00', NULL, NULL), \
           ('00000000-0000-0000-0000-0000000000c3', 'unverified@example.com', NULL, NULL, NULL)"
    ))
    .await
    .unwrap();
    drop(db);

    let db = connect(&config).await.expect("migrates the rest");
    let rows = strings(
        &db,
        "SELECT email || ' ' || coalesce(to_char(invite_unsure_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI'), 'none') AS v \
         FROM waitlist_signups ORDER BY email",
    )
    .await;
    assert_eq!(
        rows,
        [
            "old-approved@example.com none",
            "unverified@example.com none",
            "waiting@example.com none",
        ]
    );
    let column = strings(
        &db,
        "SELECT data_type || ' ' || is_nullable AS v FROM information_schema.columns \
         WHERE table_name = 'waitlist_signups' AND column_name = 'invite_unsure_at'",
    )
    .await;
    assert_eq!(column, ["timestamp with time zone YES"]);

    // A second boot has nothing to run and leaves a recorded time as it is.
    db.execute_unprepared(
        "UPDATE waitlist_signups SET invite_unsure_at = '2026-12-01 10:00:00+00' \
         WHERE email = 'old-approved@example.com'",
    )
    .await
    .unwrap();
    drop(db);
    let db = connect(&config).await.expect("migrates again");
    let again = strings(
        &db,
        "SELECT to_char(invite_unsure_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI') AS v FROM waitlist_signups \
         WHERE email = 'old-approved@example.com'",
    )
    .await;
    assert_eq!(again, ["2026-12-01 10:00"]);
    drop(db);
    admin
        .execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
}

/// Deleting a row looks for the rows that point at it, which reads the whole table when no index
/// starts with the pointing column. That is once per deleted row, so every table that points at
/// what goes by the thousand (a disconnect, the retention purge, a team's delete) needs one. An
/// index with any other condition than `IS NOT NULL` cannot answer that search.
#[tokio::test]
async fn what_points_at_rows_deleted_by_the_thousand_has_an_index() {
    let config = Config::from_env().expect("test config");
    let db = connect(&config).await.expect("migrates");
    let without = strings(
        &db,
        "SELECT c.conrelid::regclass::text || '.' || a.attname AS v \
         FROM pg_constraint c \
         JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = c.conkey[1] \
         WHERE c.contype = 'f' AND c.confrelid IN \
           ('inbox_items'::regclass, 'contacts'::regclass, 'post_targets'::regclass) \
         AND NOT EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = c.conrelid \
           AND i.indisvalid AND i.indkey[0] = c.conkey[1] \
           AND (i.indpred IS NULL OR pg_get_expr(i.indpred, i.indrelid) \
             = '(' || quote_ident(a.attname) || ' IS NOT NULL)')) \
         ORDER BY v",
    )
    .await;
    assert_eq!(without, Vec::<String>::new());
}

/// Every DM asks whether a waiting flow already took it as its answer, and the Automations page
/// counts the runs of one team: without an index of their own both read the runs of every team.
/// An index with any other condition than `IS NOT NULL` cannot answer them.
#[tokio::test]
async fn a_teams_runs_and_an_answers_run_are_found_by_index() {
    let config = Config::from_env().expect("test config");
    let db = connect(&config).await.expect("migrates");
    let found = strings(
        &db,
        "SELECT DISTINCT a.attname::text AS v FROM pg_index i \
         JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0] \
         WHERE i.indrelid = 'automation_runs'::regclass AND i.indisvalid \
         AND a.attname IN ('reply_item_id', 'team_id') \
         AND (i.indpred IS NULL OR pg_get_expr(i.indpred, i.indrelid) \
           = '(' || quote_ident(a.attname) || ' IS NOT NULL)') \
         ORDER BY v",
    )
    .await;
    assert_eq!(found, ["reply_item_id", "team_id"]);
}
