//! Routes of `social_sets`.
use crate::http::{handlers::social_sets, middleware::flow::Flow};

super::endpoints! {
    get "/v1/social-sets", Flow::V1, crate::http::limits::MAX_BODY_BYTES => social_sets::list;
    post "/v1/social-sets", Flow::V1, crate::http::limits::MAX_BODY_BYTES => social_sets::create;
    patch "/v1/social-sets/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => social_sets::rename;
    delete "/v1/social-sets/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => social_sets::destroy;
    post "/v1/social-sets/{id}/restore", Flow::V1, crate::http::limits::MAX_BODY_BYTES => social_sets::restore;
}
