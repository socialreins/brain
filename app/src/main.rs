//! `brain-laravel`: brain on the Laravel Rust router (decision 0049), the only server binary. Startup,
//! shutdown and drains are `app::server`.
use std::process::ExitCode;

use app::{bootstrap, server};

#[tokio::main]
async fn main() -> ExitCode {
    server::main_with(|state, config| async move { bootstrap::front(state, &config).await }).await
}
