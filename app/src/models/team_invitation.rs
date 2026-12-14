use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// An invitation to a team, found by the hash of the token in its emailed link
/// (`http::handlers::teams`).
#[model(table = "team_invitations")]
pub struct TeamInvitation {
    pub id: Uuid,
    pub team_id: Uuid,
    /// Always lowercased; only the user with this email can accept.
    pub email: String,
    /// `admin` or `member`.
    pub role: String,
    /// SHA-256 hex of the token in the emailed link.
    pub token_hash: String,
    pub invited_by: Option<Uuid>,
    pub expires_at: Timestamp,
    #[default]
    pub created_at: Timestamp,
}
