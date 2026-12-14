use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A newsletter sign-up of a team (`http::handlers::subscribers`; the confirmation flow and the
/// unsubscribe token are read and written with SQL there, and in `services::newsletters`).
#[model(table = "subscribers")]
pub struct NewsletterSubscriber {
    pub id: Uuid,
    pub team_id: Uuid,
    /// Always lowercased; one row per team and email.
    pub email: String,
    /// The public page the first sign-up came from.
    pub page_code: Option<String>,
    /// SHA-256 hex of the token in the latest confirmation email.
    pub verify_token_hash: Option<String>,
    /// When the latest confirmation email was sent, for the resend throttle.
    pub verify_sent_at: Option<Timestamp>,
    /// When the emailed link was first confirmed; `None` until then.
    pub verified_at: Option<Timestamp>,
    /// When the person unsubscribed; never mailed while set. Confirming a new sign-up clears it.
    pub unsubscribed_at: Option<Timestamp>,
    #[default]
    pub created_at: Timestamp,
}
