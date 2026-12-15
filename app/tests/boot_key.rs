//! The real `brain-laravel` binary against a database sealed with one key, started with another:
//! it stops before serving, says why, and writes nothing. Needs a Postgres at `DATABASE_URL`
//! (see README); each test has its own new database.
use std::{
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use app::{
    config::Config,
    connect,
    database::{ConnectionTrait, DatabaseConnection, DbBackend, Statement},
};
use serial_test::serial;
use socialreins_core::crypto::Cipher;

const KEY_A: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const KEY_B: &str = "HwAeAB0AHAAbABoAGQAYABcAFgAVABQAEwASABEAEAA=";

struct Booted {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Drop for Booted {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.log);
    }
}

impl Booted {
    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// The exit status once the process has stopped by itself, or a failure after `wait`.
    async fn exited(&mut self, wait: Duration) -> ExitStatus {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                started.elapsed() < wait,
                "brain is still running:\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Waits until `/health` answers, or fails with the log when the process exits first.
    async fn up(&mut self) {
        let started = Instant::now();
        let client = reqwest::Client::new();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("brain exited at start ({status}):\n{}", self.log());
            }
            if let Ok(res) = client
                .get(format!("http://127.0.0.1:{}/health", self.port))
                .send()
                .await
            {
                if res.status().is_success() {
                    return;
                }
            }
            assert!(
                started.elapsed() < Duration::from_secs(90),
                "brain did not come up:\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
}

/// Starts brain with ONLY `DATABASE_URL`, `ENCRYPTION_KEY`, mail in the log, a free port and `extra`.
fn start(url: &str, key: &str, extra: &[(&str, &str)]) -> Booted {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log = std::env::temp_dir().join(format!("brain-boot-key-{}.log", uuid::Uuid::now_v7()));
    let file = std::fs::File::create(&log).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_brain-laravel"))
        .env_clear()
        .env("DATABASE_URL", url)
        .env("ENCRYPTION_KEY", key)
        .env("MAIL_LOG", "true")
        .env("PORT", port.to_string())
        .envs(extra.iter().copied())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .stdin(Stdio::null())
        .spawn()
        .expect("the brain binary starts");
    Booted { child, port, log }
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

/// A new migrated database holding one secret setting sealed with `KEY_A`, as the admin console
/// saves it, and its URL.
async fn sealed_database(config: &Config, name: &str) -> (DatabaseConnection, String) {
    let (server, _) = config.database_url.rsplit_once('/').unwrap();
    admin(config)
        .await
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    let url = format!("{server}/{name}");
    let mut config = config.clone();
    config.database_url = url.clone();
    let db = connect(&config).await.expect("migrated database");
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO app_settings (key, sealed) VALUES ('ai.server_key', $1)",
        [Cipher::from_base64(KEY_A)
            .unwrap()
            .encrypt(b"sk-test")
            .into()],
    ))
    .await
    .unwrap();
    (db, url)
}

async fn rows(db: &DatabaseConnection) -> (Vec<u8>, i64) {
    let sealed = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT sealed FROM app_settings WHERE key = 'ai.server_key'".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "sealed")
        .unwrap();
    let checks = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS n FROM key_check".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "n")
        .unwrap();
    (sealed, checks)
}

async fn drop_database(config: &Config, name: &str) {
    admin(config)
        .await
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await
        .unwrap();
}

#[tokio::test]
#[serial]
async fn a_wrong_key_stops_brain_before_it_serves_and_writes_nothing_then_the_right_key_starts() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let name = format!("bootkey_{}", uuid::Uuid::now_v7().simple());
    let (db, url) = sealed_database(&config, &name).await;
    let (sealed, _) = rows(&db).await;

    let mut wrong = start(&url, KEY_B, &[]);
    let status = wrong.exited(Duration::from_secs(60)).await;
    assert!(!status.success(), "{}", wrong.log());
    let log = wrong.log();
    assert!(
        log.contains(
            "ENCRYPTION_KEY does not match the key that sealed this database: nothing was changed. \
             Use the original key."
        ),
        "{log}"
    );
    assert!(!log.contains("listening"), "it never served:\n{log}");
    assert_eq!(
        rows(&db).await,
        (sealed.clone(), 0),
        "the sealed row is as it was and no check was recorded"
    );
    drop(wrong);

    let mut right = start(&url, KEY_A, &[]);
    right.up().await;
    assert_eq!(
        rows(&db).await,
        (sealed, 1),
        "the right key records the check"
    );
    drop(right);

    // A restart on the wrong key is still refused, now by the recorded check.
    let mut again = start(&url, KEY_B, &[]);
    assert!(!again.exited(Duration::from_secs(60)).await.success());
    drop(again);
    db.close().await.unwrap();
    drop_database(&config, &name).await;
}

#[tokio::test]
#[serial]
async fn accept_new_encryption_key_lets_a_lost_key_be_replaced_and_says_what_it_costs() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let name = format!("bootkey_{}", uuid::Uuid::now_v7().simple());
    let (db, url) = sealed_database(&config, &name).await;

    let mut brain = start(&url, KEY_B, &[("ACCEPT_NEW_ENCRYPTION_KEY", "true")]);
    brain.up().await;
    let log = brain.log();
    assert!(
        log.contains("ACCEPT_NEW_ENCRYPTION_KEY") && log.contains("connect each account again"),
        "{log}"
    );
    drop(brain);

    // The variable is gone and the new key is the key now; the old one is refused.
    let mut next = start(&url, KEY_B, &[]);
    next.up().await;
    drop(next);
    let mut old = start(&url, KEY_A, &[]);
    assert!(!old.exited(Duration::from_secs(60)).await.success());
    drop(old);
    db.close().await.unwrap();
    drop_database(&config, &name).await;
}

#[tokio::test]
#[serial]
async fn a_new_database_starts_on_any_valid_key() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let name = format!("bootkey_{}", uuid::Uuid::now_v7().simple());
    let (db, url) = sealed_database(&config, &name).await;
    db.execute_unprepared("DELETE FROM app_settings")
        .await
        .unwrap();

    let mut brain = start(&url, KEY_B, &[]);
    brain.up().await;
    drop(brain);
    db.close().await.unwrap();
    drop_database(&config, &name).await;
}
