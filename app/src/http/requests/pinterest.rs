//! What `pinterest` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct DefaultBoard {
    /// One of the account's boards, or `null` to have none.
    pub default_board_id: Option<String>,
}
