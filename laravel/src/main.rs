//! `brain-laravel`: brain on the Laravel Rust router (decision 0049), the only server binary. Startup,
//! shutdown and drains are `socialreins_brain::server`.
use std::process::ExitCode;

use socialreins_brain::server;
use socialreins_brain_laravel::app;

#[tokio::main]
async fn main() -> ExitCode {
    server::main_with(|state, config| async move { app::front(state, &config).await }).await
}
