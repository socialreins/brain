//! What `subscribers` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct Subscribe {
    pub email: String,
    /// The Turnstile widget's token; required when `GET /auth/providers` gives a
    /// `turnstile_site_key`, else ignored.
    pub turnstile_token: Option<String>,
}

#[derive(Deserialize)]
pub struct UnsubscribeQuery {
    pub token: Option<String>,
}
