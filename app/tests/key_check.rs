//! `ENCRYPTION_KEY` is checked against what the database already holds before brain serves: a
//! well-formed key that is not the one that sealed the data is refused at start, and nothing is
//! written. Each test has its own new database on the Postgres at `DATABASE_URL`.
use app::{
    config::Config,
    connect,
    database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement},
    services::key_check::{self, Error, Outcome},
};
use serial_test::serial;
use socialreins_core::crypto::Cipher;
use uuid::Uuid;

const KEY_A: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const KEY_B: &str = "HwAeAB0AHAAbABoAGQAYABcAFgAVABQAEwASABEAEAA=";

fn cipher(key: &str) -> Cipher {
    Cipher::from_base64(key).unwrap()
}

/// A new, migrated database; dropped when the test calls `drop_database`.
async fn database() -> (DatabaseConnection, Config, String) {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let name = format!("keycheck_{}", Uuid::now_v7().simple());
    admin(&config)
        .await
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    let server = config.database_url.rsplit_once('/').unwrap().0.to_owned();
    config.database_url = format!("{server}/{name}");
    (connect(&config).await.expect("migrated"), config, name)
}

async fn admin(config: &Config) -> DatabaseConnection {
    let (server, _) = config.database_url.rsplit_once('/').unwrap();
    app::database::connect(app::database::Settings {
        url: &format!("{server}/postgres"),
        max_connections: 2,
        statement_timeout: 0,
        idle_in_transaction_timeout: 0,
    })
    .await
    .expect("admin connection")
}

async fn drop_database(db: DatabaseConnection, config: &Config, name: &str) {
    db.close().await.unwrap();
    admin(config)
        .await
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await
        .unwrap();
}

/// A secret setting sealed by `cipher`, as the admin console saves one.
async fn seal_setting(db: &DatabaseConnection, key: &str, cipher: &Cipher) {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO app_settings (key, sealed) VALUES ($1, $2)",
        [key.into(), cipher.encrypt(b"a secret").into()],
    ))
    .await
    .unwrap();
}

/// A setting whose sealed bytes open under no key.
async fn corrupt_setting(db: &DatabaseConnection, key: &str) {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO app_settings (key, sealed) VALUES ($1, $2)",
        [key.into(), vec![1u8, 2, 3].into()],
    ))
    .await
    .unwrap();
}

async fn canary(db: &DatabaseConnection) -> Option<Vec<u8>> {
    db.query_one_raw(Statement::from_string(
        DbBackend::Postgres,
        "SELECT sealed FROM key_check".to_owned(),
    ))
    .await
    .unwrap()
    .map(|row| row.try_get("", "sealed").unwrap())
}

/// Every row of the tables that hold secrets, as one string, to prove a refused start wrote
/// nothing.
async fn snapshot(db: &DatabaseConnection) -> String {
    let rows = db
        .query_all_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT 'app_settings' AS t, md5(string_agg(app_settings::text, ',' ORDER BY key)) AS h \
             FROM app_settings \
             UNION ALL SELECT 'key_check', md5(string_agg(key_check::text, ',')) FROM key_check \
             UNION ALL SELECT 'social_accounts', md5(string_agg(social_accounts::text, ',' ORDER BY id)) \
             FROM social_accounts"
                .to_owned(),
        ))
        .await
        .unwrap();
    rows.iter()
        .map(|r| {
            format!(
                "{}={:?}",
                r.try_get::<String>("", "t").unwrap(),
                r.try_get::<Option<String>>("", "h").unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

#[tokio::test]
#[serial]
async fn an_empty_database_starts_with_any_valid_key_and_records_the_check() {
    let (db, config, name) = database().await;
    assert_eq!(canary(&db).await, None);

    let outcome = key_check::verify(&db, &cipher(KEY_A), false).await.unwrap();

    assert_eq!(outcome, Outcome::Recorded);
    let sealed = canary(&db).await.expect("the check is recorded");
    assert!(cipher(KEY_A).decrypt(&sealed).is_some());
    assert!(cipher(KEY_B).decrypt(&sealed).is_none());
    drop_database(db, &config, &name).await;
}

#[tokio::test]
#[serial]
async fn the_recorded_check_survives_a_restart_and_refuses_another_key_even_with_no_sealed_rows() {
    let (db, config, name) = database().await;
    key_check::verify(&db, &cipher(KEY_A), false).await.unwrap();
    let first = canary(&db).await.unwrap();

    // The next start, same key: it opens, and the stored check is left as it is.
    let outcome = key_check::verify(&db, &cipher(KEY_A), false).await.unwrap();
    assert_eq!(outcome, Outcome::Checked);
    assert_eq!(canary(&db).await.unwrap(), first);

    // A well-formed other key: refused, nothing written, though there is no other sealed row.
    let err = key_check::verify(&db, &cipher(KEY_B), false)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Mismatch));
    assert_eq!(canary(&db).await.unwrap(), first);
    drop_database(db, &config, &name).await;
}

#[tokio::test]
#[serial]
async fn a_wrong_key_with_sealed_data_is_refused_with_the_message_and_nothing_is_written() {
    let (db, config, name) = database().await;
    seal_setting(&db, "ai.server_key", &cipher(KEY_A)).await;
    seal_setting(&db, "x.client_secret", &cipher(KEY_A)).await;
    let before = snapshot(&db).await;

    let err = key_check::verify(&db, &cipher(KEY_B), false)
        .await
        .unwrap_err();

    assert!(matches!(err, Error::Mismatch));
    assert_eq!(
        err.to_string(),
        "ENCRYPTION_KEY does not match the key that sealed this database: nothing was changed. \
         Use the original key."
    );
    assert_eq!(canary(&db).await, None, "no check is recorded by a refusal");
    assert_eq!(snapshot(&db).await, before);
    drop_database(db, &config, &name).await;
}

#[tokio::test]
#[serial]
async fn a_database_from_before_the_check_is_checked_on_its_sealed_rows_and_then_records_it() {
    let (db, config, name) = database().await;
    // What an install of an older release has: sealed rows and no check.
    seal_setting(&db, "ai.server_key", &cipher(KEY_A)).await;
    assert_eq!(canary(&db).await, None);

    let outcome = key_check::verify(&db, &cipher(KEY_A), false).await.unwrap();

    assert_eq!(outcome, Outcome::Sampled);
    assert!(cipher(KEY_A)
        .decrypt(&canary(&db).await.expect("recorded after the sample opened"))
        .is_some());
    // From now on the check itself answers, whatever the rows are.
    db.execute_unprepared("DELETE FROM app_settings")
        .await
        .unwrap();
    assert!(key_check::verify(&db, &cipher(KEY_B), false).await.is_err());
    assert_eq!(
        key_check::verify(&db, &cipher(KEY_A), false).await.unwrap(),
        Outcome::Checked
    );
    drop_database(db, &config, &name).await;
}

#[tokio::test]
#[serial]
async fn one_corrupt_row_does_not_stop_the_start_but_only_corrupt_rows_do() {
    let (db, config, name) = database().await;
    corrupt_setting(&db, "a.broken").await;
    seal_setting(&db, "b.good", &cipher(KEY_A)).await;

    let outcome = key_check::verify(&db, &cipher(KEY_A), false).await.unwrap();
    assert_eq!(outcome, Outcome::Sampled);
    drop_database(db, &config, &name).await;

    // With every row corrupt there is nothing to prove the key by: refused.
    let (db, config, name) = database().await;
    corrupt_setting(&db, "a.broken").await;
    corrupt_setting(&db, "b.broken").await;
    let err = key_check::verify(&db, &cipher(KEY_A), false)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Mismatch));
    assert_eq!(canary(&db).await, None);
    drop_database(db, &config, &name).await;
}

#[tokio::test]
#[serial]
async fn account_tokens_and_other_sealed_tables_are_sampled_too() {
    let (db, config, name) = database().await;
    let (team, account) = (Uuid::now_v7(), Uuid::now_v7());
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO teams (id, name, code) VALUES ($1, 'keycheck', 'aaaab2')",
        [team.into()],
    ))
    .await
    .unwrap();
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO social_accounts (id, team_id, provider, external_id, access_token) \
         VALUES ($1, $2, 'telegram', 'chat', $3)",
        [
            account.into(),
            team.into(),
            cipher(KEY_A).encrypt(b"bot token").into(),
        ],
    ))
    .await
    .unwrap();
    let before = snapshot(&db).await;

    let err = key_check::verify(&db, &cipher(KEY_B), false)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Mismatch));
    assert_eq!(snapshot(&db).await, before, "the token row is untouched");
    assert_eq!(
        key_check::verify(&db, &cipher(KEY_A), false).await.unwrap(),
        Outcome::Sampled
    );
    drop_database(db, &config, &name).await;
}

#[tokio::test]
#[serial]
async fn a_replaced_key_is_taken_only_when_the_operator_says_so() {
    let (db, config, name) = database().await;
    seal_setting(&db, "ai.server_key", &cipher(KEY_A)).await;
    key_check::verify(&db, &cipher(KEY_A), false).await.unwrap();

    // The original key is lost: the new one is taken on request, and replaces the check.
    let outcome = key_check::verify(&db, &cipher(KEY_B), true).await.unwrap();
    assert_eq!(outcome, Outcome::Replaced);
    assert_eq!(
        key_check::verify(&db, &cipher(KEY_B), false).await.unwrap(),
        Outcome::Checked
    );
    assert!(key_check::verify(&db, &cipher(KEY_A), false).await.is_err());

    // With the request left on and the key unchanged, nothing is replaced.
    assert_eq!(
        key_check::verify(&db, &cipher(KEY_B), true).await.unwrap(),
        Outcome::Checked
    );
    drop_database(db, &config, &name).await;
}
