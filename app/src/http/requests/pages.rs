//! What `pages` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct PageInput {
    pub enabled: bool,
    /// Free text shown on the page (resources, links). At most 5000 characters.
    pub details: String,
}

#[derive(Deserialize, ToSchema)]
pub struct NewReport {
    /// `phishing`, `spam`, `illegal` or `other`.
    pub reason: String,
    /// What is wrong, at most 1000 characters. Optional.
    pub message: Option<String>,
    /// Where an answer may go. Optional.
    pub email: Option<String>,
    /// The Turnstile widget's token; required when `GET /auth/providers` gives a
    /// `turnstile_site_key`, else ignored.
    pub turnstile_token: Option<String>,
}
