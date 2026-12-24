use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A bearer secret owned by a team (`http::handlers::api_tokens`). Only the SHA-256 of the
/// secret is stored.
#[model(table = "api_tokens")]
pub struct ApiToken {
    pub id: Uuid,
    pub team_id: Uuid,
    /// `None`: a whole-team token.
    pub social_set_id: Option<Uuid>,
    pub name: String,
    /// SHA-256 hex of the secret.
    pub token_hash: String,
    pub prefix_hint: String,
    pub created_by: Option<Uuid>,
    pub last_used_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
    #[default]
    pub created_at: Timestamp,
    /// Reads only: `403 read_only_token` on any write.
    #[default]
    pub read_only: bool,
    /// Set on a token an AI app got by signing in: it ends after this many days without use.
    pub idle_days: Option<i32>,
    /// May read and answer the inbox. Never on a set's token.
    #[default]
    pub inbox: bool,
}
