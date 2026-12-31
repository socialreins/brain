//! The raw SQL layer on the Laravel connection: statements, rows, arrays,
//! transactions and errors, against the test Postgres (`DATABASE_URL`).
use app::config::Config;
use app::database::{
    connect, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Settings, SqlErr, Statement,
    TransactionTrait, Value,
};
use serial_test::serial;
use uuid::Uuid;

async fn pool() -> DatabaseConnection {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    connect(Settings {
        url: &config.database_url,
        max_connections: 3,
        statement_timeout: 5,
        idle_in_transaction_timeout: 30,
    })
    .await
    .expect("database")
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

#[tokio::test]
#[serial]
async fn rows_read_back_what_was_bound() {
    let db = pool().await;
    let id = Uuid::now_v7();
    let at = chrono::DateTime::parse_from_rfc3339("2026-03-04T05:06:07+02:00").unwrap();
    let row = db
        .query_one_raw(sql(
            "SELECT $1::uuid AS id, $2::text AS s, $3::int AS i, $4::bigint AS b, $5::bool AS t, \
             $6::timestamptz AS at, $7::jsonb AS j, $8::text AS none, $9::float8 AS f",
            vec![
                id.into(),
                "text".into(),
                7i32.into(),
                8i64.into(),
                true.into(),
                at.into(),
                serde_json::json!({"a": [1]}).into(),
                None::<String>.into(),
                1.5f64.into(),
            ],
        ))
        .await
        .unwrap()
        .expect("a row");
    assert_eq!(row.try_get::<Uuid>("", "id").unwrap(), id);
    assert_eq!(row.try_get::<String>("", "s").unwrap(), "text");
    assert_eq!(row.try_get::<i32>("", "i").unwrap(), 7);
    assert_eq!(row.try_get::<i64>("", "b").unwrap(), 8);
    assert!(row.try_get::<bool>("", "t").unwrap());
    assert_eq!(
        row.try_get::<chrono::DateTime<chrono::FixedOffset>>("", "at")
            .unwrap(),
        at
    );
    assert_eq!(
        row.try_get::<serde_json::Value>("", "j").unwrap(),
        serde_json::json!({"a": [1]})
    );
    assert_eq!(row.try_get::<Option<String>>("", "none").unwrap(), None);
    assert_eq!(row.try_get::<f64>("", "f").unwrap(), 1.5);
    assert_eq!(row.try_get_by_index::<String>(1).unwrap(), "text");
    assert!(row.try_get::<String>("", "missing").is_err());
    assert!(
        row.try_get::<String>("", "none").is_err(),
        "a NULL needs an Option"
    );
}

#[tokio::test]
#[serial]
async fn arrays_are_bound_as_what_they_are() {
    let db = pool().await;
    let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
    let rows = db
        .query_all_raw(sql(
            "SELECT id::text AS id FROM unnest($1::uuid[]) AS id WHERE id = ANY($2) ORDER BY 1",
            vec![vec![a, b, Uuid::now_v7()].into(), vec![a, b].into()],
        ))
        .await
        .unwrap();
    let mut want = vec![a.to_string(), b.to_string()];
    want.sort();
    let got: Vec<String> = rows.iter().map(|r| r.try_get("", "id").unwrap()).collect();
    assert_eq!(got, want);
    let texts = db
        .query_one_raw(sql(
            "SELECT 'b' = ANY($1) AS has, 'z' = ANY($1) AS not",
            vec![vec!["a".to_owned(), "b".to_owned()].into()],
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(texts.try_get::<bool>("", "has").unwrap());
    assert!(!texts.try_get::<bool>("", "not").unwrap());
    let none = db
        .query_one_raw(sql(
            "SELECT 1 = ANY($1) AS x",
            vec![Vec::<String>::new().into()],
        ))
        .await;
    assert!(
        none.is_err(),
        "an empty list is text, so 1 = ANY is a type error, as before"
    );
}

#[tokio::test]
#[serial]
async fn a_transaction_commits_or_rolls_back_with_its_drop() {
    let db = pool().await;
    db.execute_unprepared("DROP TABLE IF EXISTS shim_tx; CREATE TABLE shim_tx (n int PRIMARY KEY)")
        .await
        .unwrap();
    let kept = db.begin().await.unwrap();
    kept.execute_raw(sql("INSERT INTO shim_tx VALUES ($1)", vec![1i32.into()]))
        .await
        .unwrap();
    // The writes show inside, not outside, until the commit.
    let count = || sql("SELECT count(*) AS n FROM shim_tx", vec![]);
    assert_eq!(
        kept.query_one_raw(count())
            .await
            .unwrap()
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_one_raw(count())
            .await
            .unwrap()
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap(),
        0
    );
    kept.commit().await.unwrap();
    {
        let dropped = db.begin().await.unwrap();
        dropped
            .execute_raw(sql("INSERT INTO shim_tx VALUES ($1)", vec![2i32.into()]))
            .await
            .unwrap();
    }
    let rolled = db.begin().await.unwrap();
    rolled
        .execute_raw(sql("INSERT INTO shim_tx VALUES ($1)", vec![3i32.into()]))
        .await
        .unwrap();
    rolled.rollback().await.unwrap();
    let n = db.query_one_raw(count()).await.unwrap().unwrap();
    assert_eq!(
        n.try_get::<i64>("", "n").unwrap(),
        1,
        "only the committed row stays"
    );
    db.execute_unprepared("DROP TABLE shim_tx").await.unwrap();
}

#[tokio::test]
#[serial]
async fn rows_affected_and_constraint_errors_are_told_apart() {
    let db = pool().await;
    db.execute_unprepared(
        "DROP TABLE IF EXISTS shim_err; CREATE TABLE shim_err (n int PRIMARY KEY); \
         INSERT INTO shim_err VALUES (1), (2), (3)",
    )
    .await
    .unwrap();
    let done = db
        .execute_raw(sql("DELETE FROM shim_err WHERE n >= $1", vec![2i32.into()]))
        .await
        .unwrap();
    assert_eq!(done.rows_affected(), 2);
    let dup = db
        .execute_raw(sql("INSERT INTO shim_err VALUES ($1)", vec![1i32.into()]))
        .await
        .expect_err("a duplicate key");
    assert!(matches!(
        dup.sql_err(),
        Some(SqlErr::UniqueConstraintViolation(_))
    ));
    let other = db
        .execute_raw(sql("SELECT nope FROM shim_err", vec![]))
        .await
        .expect_err("no such column");
    assert!(other.sql_err().is_none());
    assert!(!matches!(other, DbErr::Custom(_)));
    db.execute_unprepared("DROP TABLE shim_err").await.unwrap();
}

#[tokio::test]
#[serial]
async fn a_statement_with_returning_gives_its_rows_and_a_long_one_is_cut() {
    let db = pool().await;
    let row = db
        .query_one_raw(sql(
            "WITH made AS (SELECT $1::int AS n) SELECT n + 1 AS next FROM made",
            vec![41i32.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.try_get::<i32>("", "next").unwrap(), 42);
    let slow = db.query_one_raw(sql("SELECT pg_sleep(8)", vec![])).await;
    let why = format!("{:?}", slow.expect_err("cut after five seconds"));
    assert!(why.contains("statement timeout"), "{why}");
}

async fn count(tx: &app::database::DatabaseTransaction, table: &str) -> i64 {
    let row = tx
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!("SELECT count(*) AS n FROM {table}"),
        ))
        .await
        .unwrap()
        .unwrap();
    row.try_get::<i64>("", "n").unwrap()
}

/// A savepoint ends alone: a failed statement on it leaves the transaction around it usable,
/// a committed one keeps its writes, one dropped or rolled back undoes them.
#[tokio::test]
#[serial]
async fn a_savepoint_ends_alone() {
    let db = pool().await;
    let table = format!("sp_{}", Uuid::now_v7().simple());
    db.execute_unprepared(&format!("CREATE TABLE {table} (n int PRIMARY KEY)"))
        .await
        .unwrap();
    let tx = db.begin().await.unwrap();
    tx.execute_unprepared(&format!("INSERT INTO {table} VALUES (1)"))
        .await
        .unwrap();
    // A failure on a savepoint, then its drop: the outer transaction goes on.
    let failing = tx.begin().await.unwrap();
    assert!(failing
        .execute_unprepared(&format!("INSERT INTO {table} VALUES (1)"))
        .await
        .is_err());
    drop(failing);
    tx.execute_unprepared(&format!("INSERT INTO {table} VALUES (2)"))
        .await
        .unwrap();
    // Rolled back, it takes its writes with it; committed, it keeps them.
    let undone = tx.begin().await.unwrap();
    undone
        .execute_unprepared(&format!("INSERT INTO {table} VALUES (3)"))
        .await
        .unwrap();
    undone.rollback().await.unwrap();
    let kept = tx.begin().await.unwrap();
    kept.execute_unprepared(&format!("INSERT INTO {table} VALUES (4)"))
        .await
        .unwrap();
    kept.commit().await.unwrap();
    assert_eq!(count(&tx, &table).await, 3, "1, 2 and 4");
    tx.commit().await.unwrap();
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!("SELECT count(*) AS n FROM {table}"),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.try_get::<i64>("", "n").unwrap(), 3);
    db.execute_unprepared(&format!("DROP TABLE {table}"))
        .await
        .unwrap();
}

#[tokio::test]
#[serial]
async fn numbers_come_back_once_for_each_row_that_is_there() {
    let db = pool().await;
    let (a, b, gone) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    db.execute_unprepared(&format!(
        "DROP TABLE IF EXISTS numbers_read; \
         CREATE TABLE numbers_read (id uuid PRIMARY KEY, number bigint NOT NULL); \
         INSERT INTO numbers_read VALUES ('{a}', 1), ('{b}', 2), ('{}', 3)",
        Uuid::now_v7()
    ))
    .await
    .unwrap();
    // A page names one person many times, and someone who is deleted.
    let asked = app::services::numbered::numbers(&db, "numbers_read", [a, b, a, gone, a]).await;
    assert_eq!(asked.unwrap(), [(a, 1), (b, 2)].into());
    let none = app::services::numbered::numbers(&db, "numbers_read", []).await;
    assert!(none.unwrap().is_empty());
    db.execute_unprepared("DROP TABLE numbers_read")
        .await
        .unwrap();
}
