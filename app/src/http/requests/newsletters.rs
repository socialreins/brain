//! What `newsletters` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewsletterInput {
    /// 1 to 150 characters after trimming, one line.
    pub subject: String,
    /// 1 to 20000 characters after trimming, at most 20 links.
    pub body: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SendInput {
    /// How many people the sender expects to mail: the team's confirmed subscribers who did
    /// not unsubscribe.
    pub confirm_total: u64,
}
