use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// An email on the waitlist (`http::handlers::waitlist`, approved and removed in `admin`).
#[model]
pub struct WaitlistSignup {
    pub id: Uuid,
    /// Always lowercased.
    pub email: String,
    pub source: Option<String>,
    #[default]
    pub created_at: Timestamp,
    /// When the emailed link was first opened; `None` until then.
    pub verified_at: Option<Timestamp>,
    /// SHA-256 hex of the token in the latest confirmation email.
    pub verify_token_hash: Option<String>,
    /// When the latest confirmation email was sent, for the resend throttle.
    pub verify_sent_at: Option<Timestamp>,
    /// When an admin approved the email: it may sign up whatever the sign-up rules say.
    pub approved_at: Option<Timestamp>,
    /// When the invite mail last went out (`approve`, the batch invite or a resend). `None`: it did
    /// not, or the signup is not approved. An approval from before this column counts as sent.
    pub invite_sent_at: Option<Timestamp>,
    /// When an invite mail may have gone out although nobody could confirm it (the provider did
    /// not answer in time). `None` once a later mail went out or when it was never unsure.
    pub invite_unsure_at: Option<Timestamp>,
    /// What the joiner asked to be called, set after joining and frozen once verified. Unproven.
    pub name: Option<String>,
    /// SHA-256 hex of the `name_token` the join answered; set on a new row only.
    pub name_token_hash: Option<String>,
}
