//! Routes of `meta_webhook`.
use crate::http::{handlers::meta_webhook, middleware::flow::Flow};

super::endpoints! {
    get "/webhooks/meta", Flow::Plain, meta_webhook::MAX_BODY_BYTES => meta_webhook::verify;
    post "/webhooks/meta", Flow::Plain, meta_webhook::MAX_BODY_BYTES => meta_webhook::receive;
}
