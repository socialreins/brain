//! What `x` accepts: the bodies and queries its handlers read.
#[derive(serde::Deserialize)]
pub struct Start {
    /// `1`: also ask for the inbox's DM, like and hide permissions.
    pub inbox: Option<String>,
}
