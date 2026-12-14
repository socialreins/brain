//! What `pinterest` answers: the shapes its handlers serialise.
use crate::services::connectors::pinterest::Board;
use serde::Serialize;
use utoipa::ToSchema;

/// An account's boards, for the post editor.
#[derive(Serialize, ToSchema)]
pub struct Boards {
    pub boards: Vec<Board>,
    /// The board a pin goes to when the post names none; absent when none is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_board_id: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct DefaultBoardSaved {
    pub default_board_id: Option<String>,
    pub default_board_name: Option<String>,
}
