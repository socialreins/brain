//! Routes of `self_check`.
use crate::http::{handlers::self_check, middleware::flow::Flow};

super::endpoints! {
    post "/webhooks/self-check", Flow::Plain, crate::http::limits::MAX_BODY_BYTES => self_check::receive;
}
