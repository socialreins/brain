//! Routes of `api_tokens`.
use crate::http::{handlers::api_tokens, middleware::flow::Flow};

super::endpoints! {
    post "/v1/api-tokens", Flow::V1, crate::http::limits::MAX_BODY_BYTES => api_tokens::create;
    delete "/v1/api-tokens/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => api_tokens::revoke;
}
