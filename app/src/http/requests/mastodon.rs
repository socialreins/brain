//! What `mastodon` accepts: the bodies and queries its handlers read.
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Start {
    /// The server, as the user typed it (`mastodon.social`, a link to it, or `@user@server`).
    pub host: Option<String>,
}
