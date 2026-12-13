//! Routes of `idempotency`.
use crate::http::{handlers::idempotency, middleware::flow::Flow};

super::endpoints! {
    get "/v1/idempotency/{key}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => idempotency::lookup;
}
