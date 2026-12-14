//! What `google` accepts: the bodies and queries its handlers read.
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Start {
    pub next: Option<String>,
    /// `login`: only sign in to an existing account, never create one.
    pub mode: Option<String>,
}

#[derive(Deserialize)]
pub struct Callback {
    pub code: Option<String>,
    pub state: Option<String>,
}
