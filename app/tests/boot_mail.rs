//! Boot with the mail the admin panel saved (Admin > Settings > Email) and none in the
//! environment, against a real Postgres at `DATABASE_URL` (see README). Each test starts the real
//! `brain-laravel` binary with a bare environment, as Railway or Compose does after someone
//! removed `MAIL_LOG` because email works in the panel.
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use app::{config::Config, connect, database::ConnectionTrait};
use serial_test::serial;

/// A brain process over its own new database. Dropping it kills the process.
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
    /// What the process wrote so far.
    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// Waits until the server answers `/health`, or fails with the log when the process exits
    /// first (a boot loop on the platform).
    async fn up(&mut self) {
        let started = Instant::now();
        let client = reqwest::Client::new();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                panic!("brain exited at start ({status}):\n{}", self.log());
            }
            if let Ok(res) = client.get(self.url("/health")).send().await {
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

    async fn providers(&self) -> serde_json::Value {
        reqwest::get(self.url("/auth/providers"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

/// A new empty, migrated database named `name`, and its URL.
async fn database(config: &Config, name: &str) -> (app::database::DatabaseConnection, String) {
    let (server, _) = config.database_url.rsplit_once('/').unwrap();
    let admin = app::database::connect(app::database::Settings {
        url: &format!("{server}/postgres"),
        max_connections: 2,
        statement_timeout: 0,
        idle_in_transaction_timeout: 0,
    })
    .await
    .expect("a postgres database to create test databases in");
    admin
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    let url = format!("{server}/{name}");
    let mut config = config.clone();
    config.database_url = url.clone();
    (connect(&config).await.expect("migrated database"), url)
}

/// Starts brain with ONLY `DATABASE_URL`, `ENCRYPTION_KEY`, a free port and `extra` in its
/// environment: no mail variable unless `extra` names one.
fn start(url: &str, extra: &[(&str, &str)]) -> Booted {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log = std::env::temp_dir().join(format!("brain-boot-mail-{}.log", uuid::Uuid::now_v7()));
    let file = std::fs::File::create(&log).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_brain-laravel"))
        .env_clear()
        .env("DATABASE_URL", url)
        .env("ENCRYPTION_KEY", std::env::var("ENCRYPTION_KEY").unwrap())
        .env("PORT", port.to_string())
        .envs(extra.iter().copied())
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .stdin(Stdio::null())
        .spawn()
        .expect("the brain binary starts");
    Booted { child, port, log }
}

/// What Admin > Settings > Email saves for an SMTP server nothing listens on (so the test sends
/// no mail anywhere), through the same `AppSettings::save` the console calls.
async fn save_mail_in_the_panel(db: &app::database::DatabaseConnection, config: &Config) {
    let admin = uuid::Uuid::now_v7();
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, email, name) VALUES ('{admin}', 'admin@example.com', 'Admin')"
    ))
    .await
    .unwrap();
    let state = app::state::AppState::new(db.clone(), config);
    let values = [
        ("mail.smtp_url", "smtp://user:pass@127.0.0.1:9"),
        ("mail.from", "SocialReins <hello@example.com>"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    state
        .settings
        .save(db, admin, values)
        .await
        .map_err(|_| "save")
        .expect("the panel's mail settings are saved");
}

async fn drop_database(config: &Config, name: &str) {
    let (server, _) = config.database_url.rsplit_once('/').unwrap();
    let admin = app::database::connect(app::database::Settings {
        url: &format!("{server}/postgres"),
        max_connections: 2,
        statement_timeout: 0,
        idle_in_transaction_timeout: 0,
    })
    .await
    .unwrap();
    admin
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await
        .unwrap();
}

#[tokio::test]
#[serial]
async fn brain_starts_on_the_mail_saved_in_the_panel_when_the_environment_has_none() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let name = format!("bootmail_{}", uuid::Uuid::now_v7().simple());
    let (db, url) = database(&config, &name).await;
    save_mail_in_the_panel(&db, &config).await;
    db.close().await.unwrap();

    let mut brain = start(&url, &[]);
    brain.up().await;

    assert_eq!(
        brain.providers().await["mail"],
        true,
        "the saved SMTP server is the mail in force:\n{}",
        brain.log()
    );
    drop(brain);
    drop_database(&config, &name).await;
}

/// Posts a sign-in request as the web app does and returns the status.
async fn ask_for_a_link(brain: &Booted, email: &str) -> u16 {
    reqwest::Client::new()
        .post(brain.url("/auth/link"))
        .header("origin", "http://localhost:3000")
        .json(&serde_json::json!({"email": email}))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Waits until the log has `needle`.
async fn log_has(brain: &Booted, needle: &str) {
    let started = Instant::now();
    while !brain.log().contains(needle) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "no {needle:?} in:\n{}",
            brain.log()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
#[serial]
async fn no_mail_anywhere_still_starts_warns_once_and_never_logs_a_sign_in_link() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let name = format!("bootmail_{}", uuid::Uuid::now_v7().simple());
    let (db, url) = database(&config, &name).await;
    db.close().await.unwrap();

    let mut brain = start(&url, &[]);
    brain.up().await;

    assert_eq!(brain.providers().await["mail"], false);
    let log = brain.log();
    assert_eq!(
        log.matches("no mail is set up, so sign-in links cannot be sent")
            .count(),
        1,
        "one visible warning:\n{log}"
    );
    // The web app is told 202 whatever comes of the mail (it must not say who has an account),
    // and the failure is in the log, with the way out.
    assert_eq!(ask_for_a_link(&brain, "someone@example.com").await, 202);
    log_has(&brain, "magic link not sent").await;
    let log = brain.log();
    assert!(log.contains("no mail is set up: save a provider"), "{log}");
    assert!(
        !log.contains("/auth/magic/") && !log.contains("MAIL_LOG: logging mail"),
        "a sign-in link must not reach the log:\n{log}"
    );
    drop(brain);
    drop_database(&config, &name).await;
}

#[tokio::test]
#[serial]
async fn mail_log_true_still_writes_sign_in_links_to_the_log() {
    let config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let name = format!("bootmail_{}", uuid::Uuid::now_v7().simple());
    let (db, url) = database(&config, &name).await;
    db.close().await.unwrap();

    let mut brain = start(&url, &[("MAIL_LOG", "true")]);
    brain.up().await;

    assert_eq!(
        brain.providers().await["mail"],
        false,
        "the log is not mail"
    );
    assert!(!brain.log().contains("no mail is set up"));
    assert_eq!(ask_for_a_link(&brain, "someone@example.com").await, 202);
    log_has(&brain, "/auth/magic/").await;
    drop(brain);
    drop_database(&config, &name).await;
}
