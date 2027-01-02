//! What `auth` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize)]
pub struct LinkRequest {
    pub email: String,
    /// The name for a new account, from the sign-up form. An existing account keeps its own.
    pub name: Option<String>,
    /// From the login page: an email without an account gets a pointer to sign up, not a link.
    #[serde(default)]
    pub login_only: bool,
    pub turnstile_token: Option<String>,
}

#[derive(Deserialize)]
pub struct Redeem {
    pub token: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewName {
    /// 1 to 80 characters after trimming, no control characters.
    pub name: String,
}

#[derive(Deserialize, ToSchema)]
pub struct ReviewLogin {
    pub email: String,
    pub password: String,
}

#[derive(Deserialize, ToSchema)]
pub struct AcceptedTerms {
    /// The version of the text the person read: only `TERMS_VERSION` is taken.
    pub version: String,
}
