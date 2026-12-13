//! The safety net of the architecture migration (decision 0051 in ArchBoss): three snapshots that
//! must not change while the code moves into Laravel's layout, because the migration changes how brain
//! is built, never what it does.
//!
//! - the **route table**: every (method, path) the router answers;
//! - the **OpenAPI document** served at `/openapi.json`;
//! - the **database schema** a fresh database has after the migrations (tables, columns, defaults,
//!   indexes and constraints).
//!
//! A change that is meant (a new route, a new migration) is made on purpose: run the tests with
//! `UPDATE_SNAPSHOTS=1`, read the diff of `tests/snapshots/` and commit it with the change. A move
//! of code, which is every PR of the migration, must leave all three files as they are.
use std::{fs, path::PathBuf, time::Duration};

use axum_test::TestServer;
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use socialreins_brain::{config::Config, connect_when_ready, state::AppState};
use socialreins_brain_laravel::{app, moved_routes};

fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(name)
}

/// Compares `actual` with the committed snapshot, or rewrites it when `UPDATE_SNAPSHOTS` is set.
fn check(name: &str, actual: &str) {
    let file = path(name);
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        fs::write(&file, actual).expect("write the snapshot");
        return;
    }
    let expected = fs::read_to_string(&file)
        .unwrap_or_else(|e| panic!("{name} is missing ({e}); run with UPDATE_SNAPSHOTS=1"));
    if expected != actual {
        let first = expected
            .lines()
            .zip(actual.lines())
            .position(|(a, b)| a != b)
            .unwrap_or_else(|| expected.lines().count().min(actual.lines().count()));
        panic!(
            "{name} changed (first difference at line {}):\n  was: {}\n  now: {}\n\
             A code move must not change it. If the change is meant, run with UPDATE_SNAPSHOTS=1.",
            first + 1,
            expected.lines().nth(first).unwrap_or("(end)"),
            actual.lines().nth(first).unwrap_or("(end)"),
        );
    }
}

async fn state() -> (AppState, Config) {
    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    (AppState::new(db, &config), config)
}

#[test]
fn the_route_table_is_unchanged() {
    let mut routes: Vec<String> = moved_routes()
        .into_iter()
        .map(|(method, path)| format!("{method} {path}"))
        .collect();
    routes.sort();
    let before = routes.len();
    routes.dedup();
    assert_eq!(before, routes.len(), "a method and path is listed twice");
    check("routes.txt", &(routes.join("\n") + "\n"));
}

#[tokio::test]
async fn the_openapi_document_is_unchanged() {
    let (state, config) = state().await;
    let laravel = app::configure(state.clone(), &config.brain_url).create();
    laravel.boot().await.expect("laravel boots");
    let server = TestServer::new(app::compose(laravel.into_router(), state));
    let res = server.get("/openapi.json").await;
    res.assert_status_ok();
    let doc: serde_json::Value = res.json();
    check(
        "openapi.json",
        &(serde_json::to_string_pretty(&doc).expect("json") + "\n"),
    );
}

/// What a database holds after the migrations, as sorted lines: one per column, index and
/// constraint. The bookkeeping tables of the migrators are left out, so the snapshot says the same
/// before and after the Laravel migrator takes over (decision 0051).
const SCHEMA_SQL: &str = "
SELECT line FROM (
  SELECT 'column ' || c.table_name || '.' || c.column_name || ' ' || c.udt_name
         || ' null=' || c.is_nullable || ' default=' || coalesce(c.column_default, '') AS line
    FROM information_schema.columns c
    JOIN information_schema.tables t
      ON t.table_schema = c.table_schema AND t.table_name = c.table_name AND t.table_type = 'BASE TABLE'
   WHERE c.table_schema = 'public' AND c.table_name NOT IN ('seaql_migrations', 'migrations')
  UNION ALL
  SELECT 'index ' || tablename || ' ' || indexdef
    FROM pg_indexes
   WHERE schemaname = 'public' AND tablename NOT IN ('seaql_migrations', 'migrations')
  UNION ALL
  SELECT 'constraint ' || conrelid::regclass::text || ' ' || conname || ' ' || pg_get_constraintdef(oid)
    FROM pg_constraint
   WHERE connamespace = 'public'::regnamespace
     AND conrelid::regclass::text NOT IN ('seaql_migrations', 'migrations')
) s ORDER BY line";

#[tokio::test]
async fn the_database_schema_is_unchanged() {
    let (state, _) = state().await;
    let rows = state
        .db
        .query_all_raw(Statement::from_string(DbBackend::Postgres, SCHEMA_SQL))
        .await
        .expect("read the catalogs");
    let mut lines: Vec<String> = rows
        .iter()
        .map(|r| r.try_get::<String>("", "line").expect("line"))
        .collect();
    lines.sort();
    assert!(lines.len() > 500, "the schema looks empty: {}", lines.len());
    check("schema.txt", &(lines.join("\n") + "\n"));
}
