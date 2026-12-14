//! What `telegram` answers: the shapes its handlers serialise.
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct InboxState {
    pub enabled: bool,
}
