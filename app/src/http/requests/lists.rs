//! What `lists` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct ListInput {
    /// 1 to 60 characters.
    pub name: String,
    /// A live set of the team; absent for a team-wide list, or a set token's own set.
    pub social_set_id: Option<Uuid>,
    /// The description of the list's playlists, at most 1000 characters; absent is none.
    pub description: Option<String>,
    /// `public` (the default), `unlisted` or `private`.
    pub privacy: Option<String>,
}

/// Any of the three; an absent one keeps its value. Playlists that exist are updated to match.
#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct ListEdit {
    pub name: Option<String>,
    pub description: Option<String>,
    pub privacy: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct AddPost {
    pub post_id: Uuid,
    /// 1-based; absent or past the end appends. A post already in the list moves.
    pub position: Option<i32>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct Order {
    /// Every post of the list the caller sees, each once, in the new order.
    pub post_ids: Vec<Uuid>,
}
