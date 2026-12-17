//! `brain-laravel`: brain on the Laravel Rust router (decision 0049), the only server binary. Startup,
//! shutdown and drains are `app::server`.
use std::process::ExitCode;

use app::{bootstrap, server};

#[tokio::main]
async fn main() -> ExitCode {
    // `--health`: the container's healthcheck (the image has no curl or wget). It asks this server's own /health and exits.
    if std::env::args().nth(1).as_deref() == Some("--health") {
        return server::health_check().await;
    }
    server::main_with(|state, config| async move { bootstrap::front(state, &config).await }).await
}
// ci timing experiment 1
