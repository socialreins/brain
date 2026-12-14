//! A process renews the lease of every post it is running every 30 s, so a team's place stays
//! taken across replicas while it lives and frees within `publish::LEASE_MINUTES` of a crash.
use std::time::Duration;

use crate::state::AppState;

use crate::services::publish;

pub const NAME: &str = "publish leases";
pub const PERIOD: Duration = Duration::from_secs(publish::LEASE_RENEW_SECONDS);

pub async fn handle(app: AppState) {
    publish::renew_leases(&app).await
}
