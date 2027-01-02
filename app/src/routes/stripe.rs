//! Routes of `stripe`.
use crate::http::middleware::flow::Flow;
use crate::modules::billing::checkout as stripe;

super::endpoints! {
    post "/v1/team/billing/checkout", Flow::V1, crate::http::limits::MAX_BODY_BYTES => stripe::checkout;
    post "/v1/team/billing/credits", Flow::V1, crate::http::limits::MAX_BODY_BYTES => stripe::buy_credits;
    post "/v1/team/billing/portal", Flow::V1, crate::http::limits::MAX_BODY_BYTES => stripe::portal;
    post "/webhooks/stripe", Flow::Plain, stripe::MAX_BODY_BYTES => stripe::receive;
}
