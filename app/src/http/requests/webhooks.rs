//! What `webhooks` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct WebhookInput {
    /// A public `https://` URL, at most 2000 characters, without credentials.
    pub url: String,
}
