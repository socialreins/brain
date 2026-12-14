//! The `inbox_accounts` migration's statement on old-shape inboxes, in a database of its own made
//! from `DATABASE_URL` (the user must be able to create databases, as in CI). The database is
//! migrated, then put back into the shape the migration found: no `inbox_accounts`, and the
//! scope in each inbox's filters.
use std::collections::{BTreeMap, BTreeSet};

use app::database::{ConnectionTrait, DatabaseConnection};
use app::{config::Config, connect};
use serde_json::{json, Value};

/// Each inbox, by "team/name", with its accounts (by external id).
async fn held(db: &DatabaseConnection) -> BTreeMap<String, BTreeSet<String>> {
    let rows = db
        .query_all_raw(app::database::Statement::from_string(
            app::database::DbBackend::Postgres,
            "SELECT t.name || '/' || b.name AS inbox, a.external_id FROM inboxes b \
             JOIN teams t ON t.id = b.team_id \
             LEFT JOIN inbox_accounts ia ON ia.inbox_id = b.id \
             LEFT JOIN social_accounts a ON a.id = ia.social_account_id",
        ))
        .await
        .unwrap();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in rows {
        let set = out.entry(r.try_get("", "inbox").unwrap()).or_default();
        if let Some(a) = r.try_get::<Option<String>>("", "external_id").unwrap() {
            set.insert(a);
        }
    }
    out
}

async fn filters(db: &DatabaseConnection) -> BTreeMap<String, Value> {
    let rows = db
        .query_all_raw(app::database::Statement::from_string(
            app::database::DbBackend::Postgres,
            "SELECT t.name || '/' || b.name AS inbox, b.filters FROM inboxes b \
             JOIN teams t ON t.id = b.team_id",
        ))
        .await
        .unwrap();
    rows.into_iter()
        .map(|r| {
            (
                r.try_get("", "inbox").unwrap(),
                r.try_get("", "filters").unwrap(),
            )
        })
        .collect()
}

async fn shim(url: &str) -> DatabaseConnection {
    app::database::connect(app::database::Settings {
        url,
        max_connections: 2,
        statement_timeout: 0,
        idle_in_transaction_timeout: 0,
    })
    .await
    .expect("a connection")
}

#[tokio::test]
async fn backfill_keeps_each_old_scope() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let (server, _) = url.rsplit_once('/').unwrap();
    let name = format!("backfill_{}", uuid::Uuid::now_v7().simple());
    let admin = shim(&url).await;
    admin
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    config.database_url = format!("{server}/{name}");
    let db = connect(&config).await.expect("migrated");
    let app_db = db.clone();
    // The shape before the migration.
    db.execute_unprepared(
        "DROP TABLE inbox_accounts CASCADE; ALTER TABLE inboxes DROP COLUMN filters_before_accounts",
    )
    .await
    .unwrap();

    // t1: A1 bluesky, A2 facebook, A3 instagram, A4 x (no inbox). Set s holds A1 and A2; the
    // deleted set d holds A1. t2 has no custom inbox; t3 has no accounts either.
    db.execute_unprepared(
        "INSERT INTO teams (id, name, code) VALUES \
           ('00000000-0000-0000-0000-0000000000a1', 't1', 'aaaaa2'), \
           ('00000000-0000-0000-0000-0000000000a2', 't2', 'aaaaa3'), \
           ('00000000-0000-0000-0000-0000000000a3', 't3', 'aaaaa4'); \
         INSERT INTO social_accounts (id, team_id, provider, external_id, access_token) VALUES \
           ('00000000-0000-0000-0000-0000000000b1', '00000000-0000-0000-0000-0000000000a1', 'bluesky', 'A1', '\\x00'), \
           ('00000000-0000-0000-0000-0000000000b2', '00000000-0000-0000-0000-0000000000a1', 'facebook', 'A2', '\\x00'), \
           ('00000000-0000-0000-0000-0000000000b3', '00000000-0000-0000-0000-0000000000a1', 'instagram', 'A3', '\\x00'), \
           ('00000000-0000-0000-0000-0000000000b4', '00000000-0000-0000-0000-0000000000a1', 'x', 'A4', '\\x00'), \
           ('00000000-0000-0000-0000-0000000000c1', '00000000-0000-0000-0000-0000000000a2', 'bluesky', 'B1', '\\x00'), \
           ('00000000-0000-0000-0000-0000000000c2', '00000000-0000-0000-0000-0000000000a2', 'x', 'B2', '\\x00'); \
         INSERT INTO social_sets (id, team_id, name, deleted_at) VALUES \
           ('00000000-0000-0000-0000-0000000000d1', '00000000-0000-0000-0000-0000000000a1', 's', NULL), \
           ('00000000-0000-0000-0000-0000000000d2', '00000000-0000-0000-0000-0000000000a1', 'd', now()); \
         INSERT INTO social_account_social_set (social_account_id, social_set_id) VALUES \
           ('00000000-0000-0000-0000-0000000000b1', '00000000-0000-0000-0000-0000000000d1'), \
           ('00000000-0000-0000-0000-0000000000b2', '00000000-0000-0000-0000-0000000000d1'), \
           ('00000000-0000-0000-0000-0000000000b1', '00000000-0000-0000-0000-0000000000d2'); \
         INSERT INTO inboxes (id, team_id, name, is_all, filters) VALUES \
           (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'All', true, '{}'), \
           (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'set', false, \
             '{\"social_set_id\": \"00000000-0000-0000-0000-0000000000d1\"}'), \
           (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'ids', false, \
             '{\"account_ids\": [\"00000000-0000-0000-0000-0000000000b1\", \"00000000-0000-0000-0000-0000000000b3\"]}'), \
           (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'both', false, \
             '{\"social_set_id\": \"00000000-0000-0000-0000-0000000000d1\", \
               \"account_ids\": [\"00000000-0000-0000-0000-0000000000b2\", \"00000000-0000-0000-0000-0000000000b3\"]}'), \
           (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'platforms', false, \
             '{\"platforms\": [\"instagram\", \"x\"], \"kinds\": [\"dm\"]}'), \
           (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'deleted', false, \
             '{\"social_set_id\": \"00000000-0000-0000-0000-0000000000d2\"}'), \
           (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'any', false, '{}'), \
           (gen_random_uuid(), '00000000-0000-0000-0000-0000000000a2', 'All', true, '{}');",
    )
    .await
    .unwrap();

    db.execute_unprepared(app::database::backfills::inbox_accounts::UP)
        .await
        .unwrap();
    let set = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    let want: BTreeMap<String, BTreeSet<String>> = [
        ("t1/All", set(&[])),
        ("t1/set", set(&["A1", "A2"])),
        ("t1/ids", set(&["A1", "A3"])),
        ("t1/both", set(&["A2"])),
        ("t1/platforms", set(&["A3"])),
        ("t1/deleted", set(&[])),
        ("t1/any", set(&["A1", "A2", "A3"])),
        ("t2/All", set(&[])),
        ("t2/Inbox", set(&["B1"])),
        ("t3/Inbox", set(&[])),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    assert_eq!(held(&app_db).await, want);
    let now = filters(&app_db).await;
    assert_eq!(now["t1/set"], json!({}));
    assert_eq!(now["t1/both"], json!({}));
    assert_eq!(now["t1/platforms"], json!({"kinds": ["dm"]}));

    db.close().await.unwrap();
    admin
        .execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
}
