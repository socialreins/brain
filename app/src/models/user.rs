use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A person who signs in (`http::handlers::auth`).
#[model(table = "users")]
pub struct User {
    pub id: Uuid,
    /// Always lowercased.
    pub email: String,
    pub name: String,
    pub username: Option<String>,
    pub current_team_id: Option<Uuid>,
    /// The Google account (`sub`) linked by Google sign-in.
    pub google_sub: Option<String>,
    /// When the person agreed to the Terms of Service and the Privacy Policy, and the version they
    /// agreed to (`auth::TERMS_VERSION`). Both null for an account made before the app asked.
    pub terms_accepted_at: Option<Timestamp>,
    pub terms_version: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
