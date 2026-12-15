use std::{process::ExitCode, time::Duration};

use axum::Router;

use crate::{config::Config, connect_when_ready, mail, state::AppState};

use crate::services::error_tracking;

use crate::services::publish;

use crate::jobs::reply_jobs;

use crate::console::kernel;
use tracing_subscriber::{
    filter::LevelFilter, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer,
};

/// The whole life of the process, shared by every binary: error tracking, logging, the database,
/// the scheduler, `make`'s router, graceful shutdown and the drains. `make` is the Laravel router
/// of `brain-laravel` (decision 0049).
pub async fn main_with<F, Fut>(make: F) -> ExitCode
where
    F: FnOnce(AppState, Config) -> Fut,
    Fut: std::future::Future<Output = Result<Router, String>>,
{
    // Started from the legacy SENTRY_DSN fallback as early as possible; kept to the end of the process, where dropping it flushes
    // what Sentry has not sent yet. `run` starts it again if the saved settings name another DSN.
    let _error_tracking = error_tracking::init();
    // Every SQL statement is an info line from sqlx unless it is turned down, which buried the lines
    // that matter (789 of 1,102 in a minute). Slow statements still warn. RUST_LOG overrides this.
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,sqlx::query=warn"));
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(filter))
        // Only the error lines that need a person become Sentry issues; nothing else is sent. The layer is always
        // there (the DSN may come from the saved settings, read after this runs) and does nothing while Sentry is off.
        .with(sentry::integrations::tracing::ErrorLayer::new().with_filter(LevelFilter::ERROR))
        .init();
    match run(make).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "brain stopped");
            ExitCode::FAILURE
        }
    }
}

/// Listens on every address, IPv6 included. Railway's private network can be IPv6 only, and `::` takes IPv4 too on Linux;
/// a host with IPv6 switched off (some container setups) cannot bind it, so those get plain IPv4.
async fn listen(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    match tokio::net::TcpListener::bind(("::", port)).await {
        Ok(listener) => Ok(listener),
        Err(err) => {
            tracing::info!(%err, "no IPv6 here, listening on IPv4 only");
            tokio::net::TcpListener::bind(("0.0.0.0", port)).await
        }
    }
}

async fn run<F, Fut>(make: F) -> Result<(), Box<dyn std::error::Error>>
where
    F: FnOnce(AppState, Config) -> Fut,
    Fut: std::future::Future<Output = Result<Router, String>>,
{
    let config = Config::from_env()?;
    // Wait for Postgres instead of dying: a restart loop on a down database only fills the logs.
    let db = connect_when_ready(&config, Duration::from_secs(300), Duration::from_secs(5)).await?;
    if config.review_login_token.is_none() {
        crate::http::handlers::review_login::close(&db).await?;
    }
    let on_railway = std::env::var_os("RAILWAY_ENVIRONMENT").is_some();
    for warning in config.warnings(on_railway) {
        tracing::warn!("{warning}");
    }
    publish::set_drain(config.publish_drain);
    let mut state = AppState::new(db, &config);
    // The apps saved in the admin console replace the environment's, so a connect works from the
    // first request. A failed read leaves the environment's in force; the scheduler tries again.
    if let Err(e) = state.connectors.provider_apps.load(&state.db).await {
        tracing::warn!(error = %e, "saved social apps not read at start");
    }
    if let Err(e) = state.settings.load(&state.db).await {
        tracing::warn!(error = %e, "saved settings not read at start");
    }
    // Mail is settled only now: the environment's, or what the admin console saved over it.
    if state.settings.mail_provider() == "none" {
        tracing::warn!(
            "no mail is set up, so sign-in links cannot be sent. Set MAIL_LOG=true to write them to this log \
             until you save a provider in Admin > Settings > Email, or set RESEND_API_KEY or SMTP_URL"
        );
    }
    // The DSN saved in the admin console, else the environment's (already running from `init`).
    if let Some((dsn, _)) = state.settings.error_tracking() {
        error_tracking::start(&dsn);
    }
    // A saved bucket replaces the environment's store. When it cannot be built the environment's
    // stays, and the log says so.
    if let Err(e) = state.use_saved_settings() {
        tracing::warn!(error = %e, "saved storage and billing settings not used");
    }
    if let Err(e) = state.admins.load(&state.db).await {
        tracing::warn!(error = %e, "saved admins not read at start");
    }
    kernel::run(state.clone());
    let app = make(state, config.clone()).await?;
    let listener = listen(config.port).await?;
    let ip_source = if config.trust_proxy {
        "x-forwarded-for, then socket"
    } else {
        "socket"
    };
    tracing::info!(
        port = config.port,
        client_ip_source = ip_source,
        "listening"
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
    publish::drain().await;
    // Sign-in links are sent after their 202, and replies from the queue after theirs.
    tokio::join!(
        mail::drain(Duration::from_secs(20)),
        reply_jobs::drain(Duration::from_secs(20))
    );
    Ok(())
}

/// Ctrl-C locally, SIGTERM on Railway: stop accepting, finish in-flight requests, and stop
/// claiming posts (`publish::stop`); `run` then waits for the ones publishing (`publish::drain`).
async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut s) = signal(SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = term => {} }
    publish::stop();
    reply_jobs::stop();
}
