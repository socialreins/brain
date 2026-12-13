//! Routes of `stripe`.
use crate::http::{handlers::stripe, middleware::flow::Flow};

super::endpoints! {
    post "/v1/team/billing/checkout", Flow::V1, crate::http::limits::MAX_BODY_BYTES => stripe::checkout;
    post "/v1/team/billing/credits", Flow::V1, crate::http::limits::MAX_BODY_BYTES => stripe::buy_credits;
    post "/v1/team/billing/portal", Flow::V1, crate::http::limits::MAX_BODY_BYTES => stripe::portal;
    post "/webhooks/stripe", Flow::Plain, stripe::MAX_BODY_BYTES => stripe::receive;
}
