//! Routes of `labels`.
use crate::http::{handlers::labels, middleware::flow::Flow};

super::endpoints! {
    get "/v1/labels", Flow::V1, crate::http::limits::MAX_BODY_BYTES => labels::index;
    post "/v1/labels", Flow::V1, crate::http::limits::MAX_BODY_BYTES => labels::create;
    put "/v1/labels/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => labels::update;
    delete "/v1/labels/{id}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => labels::destroy;
    put "/v1/posts/{id}/labels", Flow::V1, crate::http::limits::MAX_BODY_BYTES => labels::put_post_labels;
}
