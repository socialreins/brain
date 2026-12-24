//! What `api_tokens` answers: the shapes its handlers serialise.
use crate::http::resources::teams::Team;
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct ApiToken {
    pub id: Uuid,
    pub name: String,
    /// The set the token is limited to; `null` for a whole-team token.
    pub social_set_id: Option<Uuid>,
    /// The start of the secret, e.g. `sr_set_live_a1b2`, to tell tokens apart.
    pub prefix_hint: String,
    pub created_by: Option<Uuid>,
    pub last_used_at: Option<DateTime<FixedOffset>>,
    pub expires_at: Option<DateTime<FixedOffset>>,
    pub created_at: DateTime<FixedOffset>,
    /// Reads only: any `POST`, `PUT`, `PATCH` or `DELETE` (and any `/mcp` write tool) is
    /// `403 read_only_token`.
    pub read_only: bool,
    /// May read the inbox, and answer it unless `read_only`.
    pub inbox: bool,
}

#[derive(Serialize, ToSchema)]
pub struct NewTokenReply {
    pub token: ApiToken,
    /// The bearer secret. Shown once, never again.
    pub secret: String,
}

#[derive(Serialize, ToSchema)]
pub struct SetRef {
    pub id: Uuid,
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct Me {
    /// The team; a token acts as `admin`.
    pub team: Team,
    /// The set a token is limited to.
    pub social_set: Option<SetRef>,
    /// The token's name; `null` for a session.
    pub token_name: Option<String>,
}
