//! Routes of `uploads`.
use crate::http::{handlers::uploads, middleware::flow::Flow};

super::endpoints! {
    post "/v1/uploads", Flow::V1, crate::http::limits::MAX_BODY_BYTES => uploads::create;
}
