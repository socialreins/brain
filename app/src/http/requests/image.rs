//! What `image` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct ImageQuery {
    /// The image's public https URL, percent-encoded.
    pub url: String,
}
