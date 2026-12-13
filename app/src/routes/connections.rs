//! Routes of `connections`.
use crate::http::{handlers::connections, middleware::flow::Flow};

super::endpoints! {
    get "/v1/connections", Flow::V1, crate::http::limits::MAX_BODY_BYTES => connections::list;
    get "/v1/connections/providers", Flow::V1, crate::http::limits::MAX_BODY_BYTES => connections::providers;
    post "/v1/connections/bluesky", Flow::V1, crate::http::limits::MAX_BODY_BYTES => connections::connect_bluesky;
    put "/v1/connections/{id}/sets", Flow::V1, crate::http::limits::MAX_BODY_BYTES => connections::update_sets;
    put "/v1/connections/{id}/default", Flow::V1, crate::http::limits::MAX_BODY_BYTES => connections::update_default;
    put "/v1/connections/{id}/plan", Flow::V1, crate::http::limits::MAX_BODY_BYTES => connections::update_plan;
    delete "/v1/connections/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => connections::disconnect;
}
