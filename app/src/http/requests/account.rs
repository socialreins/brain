//! What `account` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct Confirm {
    /// The account's own email address, typed to confirm.
    pub email: String,
}
