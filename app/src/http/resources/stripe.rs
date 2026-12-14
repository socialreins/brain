//! What `stripe` answers: the shapes its handlers serialise.
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub struct Redirect {
    /// A Stripe page to send the browser to.
    pub url: String,
}
