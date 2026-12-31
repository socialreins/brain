//! What `image` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct ImageQuery {
    /// The image's public https URL, percent-encoded.
    pub url: String,
    /// The size of the small copy asked for (`media::SMALL`); anything else is ignored.
    pub w: Option<String>,
}

/// The query of `/media/{name}`.
#[derive(Deserialize)]
pub struct SizeQuery {
    /// As in `ImageQuery`.
    pub w: Option<String>,
}
