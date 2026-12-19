//! The scheduler starts before the Laravel application is built (the rounds of `console::kernel`
//! begin at once, `make` boots the application after them), and a round that runs a model query
//! in a task it spawns must still find the application's scope. In production the `meta backfill`
//! round, which starts without a delay, claimed six accounts while the application was booting
//! and each account's task panicked with "`laravel::db::manager()` can only be used inside the
//! application". Needs `DATABASE_URL`, and a user that can create databases.
use std::sync::Mutex;
use std::time::Duration;

use app::bootstrap;
use app::config::Config;
use app::console::kernel;
use app::database::{connect as open, ConnectionTrait, Settings};
use app::{connect, state::AppState};
use uuid::Uuid;

static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rounds_started_before_the_application_is_built_run_in_its_scope() {
    std::panic::set_hook(Box::new(|info| {
        PANICS.lock().unwrap().push(info.to_string());
    }));
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let base = open(Settings {
        url: &config.database_url,
        max_connections: 2,
        statement_timeout: 0,
        idle_in_transaction_timeout: 0,
    })
    .await
    .expect("a connection");
    let (server, _) = config.database_url.rsplit_once('/').unwrap();
    let name = format!("boot_scheduler_{}", Uuid::now_v7().simple());
    base.execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    config.database_url = format!("{server}/{name}");
    let db = connect(&config).await.expect("migrates");
    // Six Facebook pages never read: the first `meta backfill` round claims them all and reads
    // each in a task of its own, which looks the account up with a model.
    db.execute_unprepared(
        "INSERT INTO teams (id, name, code) VALUES \
           ('00000000-0000-0000-0000-0000000000a1', 't1', 'aaaaa2'); \
         INSERT INTO social_accounts (id, team_id, provider, external_id, access_token) \
         SELECT gen_random_uuid(), '00000000-0000-0000-0000-0000000000a1', 'facebook', \
                'page' || n, '\\x00' FROM generate_series(1, 6) AS n",
    )
    .await
    .unwrap();

    // What `server::run` does: the state, then the scheduler, then the application.
    let state = AppState::new(db.clone(), &config);
    kernel::run(state.clone());
    // The application takes a moment to boot, as it does in production.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let laravel = bootstrap::configure(state.clone(), &config).create();
    laravel.boot().await.expect("laravel boots");
    state.laravel.set(laravel).ok();
    // The rounds that start at once get their turn.
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // Back to the default hook, so a failed assertion below is printed.
    let _ = std::panic::take_hook();
    let panics = PANICS.lock().unwrap().clone();
    assert!(
        panics.is_empty(),
        "a round ran outside the application: {panics:?}"
    );
    drop((state, db));
    base.execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
}
