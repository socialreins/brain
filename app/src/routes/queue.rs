//! Routes of `queue`.
use crate::http::{handlers::queue, middleware::flow::Flow};

super::endpoints! {
    get "/v1/social-sets/{id}/queue", Flow::V1, crate::http::limits::MAX_BODY_BYTES => queue::show;
    put "/v1/social-sets/{id}/queue", Flow::V1, crate::http::limits::MAX_BODY_BYTES => queue::replace;
}
