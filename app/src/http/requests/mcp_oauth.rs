//! What `mcp_oauth` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
pub struct Registration {
    pub client_name: Option<String>,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    pub token_endpoint_auth_method: Option<String>,
}

#[derive(Deserialize)]
pub struct ClientQuery {
    pub redirect_uri: Option<String>,
}

#[derive(Deserialize)]
pub struct Decision {
    pub client_id: Uuid,
    pub redirect_uri: String,
    /// `false` sends the person back to the client with `access_denied`.
    pub allow: bool,
    #[serde(default)]
    pub code_challenge: String,
    pub code_challenge_method: Option<String>,
    /// The token can only read.
    #[serde(default)]
    pub read_only: bool,
    /// The token may also read the inbox, and answer it unless `read_only`.
    #[serde(default)]
    pub inbox: bool,
    pub state: Option<String>,
    pub resource: Option<String>,
}

#[derive(Deserialize)]
pub struct TokenForm {
    pub grant_type: String,
    pub code: Option<String>,
    pub redirect_uri: Option<String>,
    pub client_id: Option<Uuid>,
    pub code_verifier: Option<String>,
}
