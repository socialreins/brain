//! What `stripe` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
pub struct CheckoutInput {
    /// `scheduler` or `automation`.
    pub plan: String,
    /// `year` (the default, two months free) or `month`.
    #[serde(default = "yearly")]
    pub interval: String,
}

#[derive(Deserialize, ToSchema)]
pub struct CreditsInput {
    /// `x100` (100 X posts) or `x500` (500 X posts).
    pub pack: String,
}

fn yearly() -> String {
    "year".into()
}
