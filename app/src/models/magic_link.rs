use laravel::model::model;
use laravel::time::Timestamp;

/// An emailed sign-in link (`http::handlers::auth`): one row per link, deleted when it is used.
#[model]
pub struct MagicLink {
    /// SHA-256 hex of the token in the emailed link.
    #[key]
    pub token_hash: String,
    /// Always lowercased. The account is created on redeem if it does not exist yet.
    pub email: String,
    /// The name asked for on sign-up, used only if this link creates the account.
    pub name: Option<String>,
    pub expires_at: Timestamp,
    #[default]
    pub created_at: Timestamp,
}
