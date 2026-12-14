use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A signed-in browser (`http::handlers::auth`): the cookie's token is kept as a hash.
#[model]
pub struct Session {
    /// SHA-256 hex of the cookie value.
    #[key]
    pub token_hash: String,
    pub user_id: Uuid,
    pub expires_at: Timestamp,
    #[default]
    pub created_at: Timestamp,
}
