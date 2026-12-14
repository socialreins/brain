use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// The state of a passkey ceremony between its start and its finish.
#[model]
pub struct PasskeyChallenge {
    pub id: Uuid,
    /// Set for a registration, `None` for a sign-in.
    pub user_id: Option<Uuid>,
    /// Serialized webauthn-rs ceremony state.
    pub state: serde_json::Value,
    pub expires_at: Timestamp,
}
