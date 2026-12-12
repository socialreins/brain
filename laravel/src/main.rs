//! `brain-laravel`: brain with the Laravel Rust front router (decision 0049). The same startup,
//! shutdown and drains as `socialreins-brain` (`socialreins_brain::server`); only the router differs.
use std::process::ExitCode;

use socialreins_brain::server;
use socialreins_brain_laravel::app;

#[tokio::main]
async fn main() -> ExitCode {
    server::main_with(|state, config| async move { app::front(state, &config).await }).await
}
