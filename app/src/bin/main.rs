use std::{process::ExitCode, time::Duration};

use socialreins_brain::{
    config::Config, connect_when_ready, controllers, mail, publish, reply_jobs, scheduler,
    state::AppState,
};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "brain stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::from_env()?;
    // Wait for Postgres instead of dying: a restart loop on a down database only fills the logs.
    let db = connect_when_ready(&config, Duration::from_secs(300), Duration::from_secs(5)).await?;
    if config.review_login_token.is_none() {
        controllers::review_login::close(&db).await?;
    }
    let on_railway = std::env::var_os("RAILWAY_ENVIRONMENT").is_some();
    for warning in config.warnings(on_railway) {
        tracing::warn!("{warning}");
    }
    publish::set_drain(config.publish_drain);
    let state = AppState::new(db, &config);
    scheduler::spawn(state.clone());
    let app = controllers::router(state, &config);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", config.port)).await?;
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
