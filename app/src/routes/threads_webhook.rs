//! Routes of `threads_webhook`.
use crate::http::{handlers::threads_webhook, middleware::flow::Flow};

super::endpoints! {
    get "/webhooks/threads", Flow::Plain, threads_webhook::MAX_BODY_BYTES => threads_webhook::verify;
    post "/webhooks/threads", Flow::Plain, threads_webhook::MAX_BODY_BYTES => threads_webhook::receive;
}
