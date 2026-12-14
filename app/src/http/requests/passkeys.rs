//! What `passkeys` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use uuid::Uuid;
use webauthn_rs::prelude::{PublicKeyCredential, RegisterPublicKeyCredential};

#[derive(Deserialize)]
pub struct RegisterFinish {
    pub challenge_id: Uuid,
    pub credential: RegisterPublicKeyCredential,
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub struct LoginFinish {
    pub challenge_id: Uuid,
    pub credential: PublicKeyCredential,
}
