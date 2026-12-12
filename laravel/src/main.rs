//! `brain-laravel`: the same startup as `brain` (app/src/bin/main.rs), serving the composed router.
//! Not the deployed binary yet; the Dockerfile still builds `brain`.
use std::{process::ExitCode, time::Duration};

use socialreins_brain::{config::Config, connect_when_ready, scheduler, state::AppState};
use socialreins_brain_laravel::app;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,sqlx::query=warn"));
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
    let db = connect_when_ready(&config, Duration::from_secs(300), Duration::from_secs(5)).await?;
    let state = AppState::new(db, &config);
    scheduler::spawn(state.clone());
    let router = app::front(state, &config).await?;
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", config.port)).await?;
    tracing::info!(port = config.port, "listening (laravel front)");
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
