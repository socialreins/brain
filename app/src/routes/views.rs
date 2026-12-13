//! Routes of `views`.
use crate::http::{handlers::views, middleware::flow::Flow};

super::endpoints! {
    get "/v1/views", Flow::V1, crate::http::limits::MAX_BODY_BYTES => views::list;
    post "/v1/views", Flow::V1, crate::http::limits::MAX_BODY_BYTES => views::create;
    put "/v1/views/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => views::update;
    delete "/v1/views/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => views::destroy;
}
