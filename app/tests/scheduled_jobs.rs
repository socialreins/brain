//! The scheduler's rounds: each one runs once, in the application, on a
//! database with nothing in it, and finishes without a panic or a hang. An empty database means no
//! account to refresh and no mail to send, so no round reaches a provider. What each round does with
//! rows is tested where its service is. Needs `DATABASE_URL`, and a user that can create databases.
use std::time::Duration;

use app::bootstrap;
use app::config::Config;
use app::database::{connect as open, ConnectionTrait, DatabaseConnection, Settings};
use app::jobs::scheduled::{
    account_archives, auth_purge, automation_flows, automation_sweep, broadcasts, feeds, inbox,
    inbox_digest, inbox_mail, inbox_retention, linkedin_inbox, mastodon_inbox, meta_backfill,
    metrics, newsletters, operator_digest, playlists, publish_leases, purge, reply_jobs,
    reply_learning, review_mail, server_settings, site_admins, social_apps, task_digest, task_mail,
    threads_inbox, tokens, unknown_outcomes, update_check, webhooks, x_credit_sweep, x_inbox,
    x_tokens, youtube_inbox,
};
use app::{connect, state::AppState};
use uuid::Uuid;

async fn admin(url: &str) -> DatabaseConnection {
    open(Settings {
        url,
        max_connections: 2,
        statement_timeout: 0,
        idle_in_transaction_timeout: 0,
    })
    .await
    .expect("a connection")
}

/// A state and application on a new, empty (migrated) database, and the database's name.
async fn empty() -> (AppState, laravel::Application, DatabaseConnection, String) {
    let mut config = Config::from_env().expect("DATABASE_URL must point at a test Postgres");
    let base = admin(&config.database_url).await;
    let (server, _) = config.database_url.rsplit_once('/').unwrap();
    let name = format!("rounds_{}", Uuid::now_v7().simple());
    base.execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    config.database_url = format!("{server}/{name}");
    let db = connect(&config).await.expect("migrates");
    let state = AppState::new(db, &config);
    let app = bootstrap::configure(state.clone(), &config).create();
    app.boot().await.expect("laravel boots");
    state.laravel.set(app.clone()).ok();
    (state, app, base, name)
}

/// One round, boxed: 33 of these futures in one test function would not fit its stack.
async fn once(
    app: &laravel::Application,
    name: &'static str,
    round: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
) {
    let run = app.scope(async move || round.await);
    tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .unwrap_or_else(|_| panic!("the {name} round did not finish"));
}

macro_rules! run_each {
    ($state:ident, $app:ident, $($round:ident),* $(,)?) => {{
        $(once(&$app, $round::NAME, Box::pin($round::handle($state.clone()))).await;)*
    }};
}

#[tokio::test]
async fn every_round_runs_once_on_an_empty_database() {
    let (state, app, base, name) = empty().await;
    run_each!(
        state,
        app,
        account_archives,
        auth_purge,
        automation_flows,
        automation_sweep,
        broadcasts,
        feeds,
        inbox,
        inbox_digest,
        inbox_mail,
        inbox_retention,
        linkedin_inbox,
        mastodon_inbox,
        meta_backfill,
        metrics,
        newsletters,
        operator_digest,
        playlists,
        publish_leases,
        purge,
        reply_jobs,
        reply_learning,
        review_mail,
        server_settings,
        site_admins,
        social_apps,
        task_digest,
        task_mail,
        threads_inbox,
        tokens,
        unknown_outcomes,
        update_check,
        webhooks,
        x_credit_sweep,
        x_inbox,
        x_tokens,
        youtube_inbox
    );
    drop((state, app));
    base.execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
}

#[test]
fn the_list_here_is_the_scheduler_s_list() {
    // `publish` has a start of its own and no `handle`; every other round is on both lists.
    let here: Vec<&str> = vec![
        account_archives::NAME,
        auth_purge::NAME,
        automation_flows::NAME,
        automation_sweep::NAME,
        broadcasts::NAME,
        feeds::NAME,
        inbox::NAME,
        inbox_digest::NAME,
        inbox_mail::NAME,
        inbox_retention::NAME,
        linkedin_inbox::NAME,
        mastodon_inbox::NAME,
        meta_backfill::NAME,
        metrics::NAME,
        newsletters::NAME,
        operator_digest::NAME,
        playlists::NAME,
        publish_leases::NAME,
        purge::NAME,
        reply_jobs::NAME,
        reply_learning::NAME,
        review_mail::NAME,
        server_settings::NAME,
        site_admins::NAME,
        social_apps::NAME,
        task_digest::NAME,
        task_mail::NAME,
        threads_inbox::NAME,
        tokens::NAME,
        unknown_outcomes::NAME,
        update_check::NAME,
        webhooks::NAME,
        x_credit_sweep::NAME,
        x_inbox::NAME,
        x_tokens::NAME,
        youtube_inbox::NAME,
    ];
    let mut kernel: Vec<&str> = app::console::kernel::NAMES
        .iter()
        .copied()
        .filter(|n| *n != "publish")
        .collect();
    let mut here = here;
    kernel.sort_unstable();
    here.sort_unstable();
    assert_eq!(here, kernel);
}
