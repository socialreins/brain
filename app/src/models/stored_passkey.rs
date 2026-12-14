use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A passkey a user registered (`http::handlers::passkeys`).
#[model(table = "passkeys")]
pub struct StoredPasskey {
    pub id: Uuid,
    pub user_id: Uuid,
    /// The authenticator's credential id, unique across users.
    pub credential_id: Vec<u8>,
    /// A serialized `webauthn_rs::prelude::Passkey`.
    pub credential: serde_json::Value,
    pub name: String,
    #[default]
    pub created_at: Timestamp,
    pub last_used_at: Option<Timestamp>,
}
