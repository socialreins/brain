use std::process::ExitCode;

use socialreins_brain::{controllers, server};

#[tokio::main]
async fn main() -> ExitCode {
    server::main_with(|state, config| async move { Ok(controllers::router(state, &config)) }).await
}
