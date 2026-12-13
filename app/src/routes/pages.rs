//! Routes of `pages`.
use crate::http::{handlers::pages, middleware::flow::Flow};

super::endpoints! {
    get "/v1/public/pages/{code}", Flow::V1, crate::http::limits::MAX_BODY_BYTES => pages::public;
    get "/v1/posts/{id}/page", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => pages::show;
    put "/v1/posts/{id}/page", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => pages::save;
    post "/v1/public/pages/{code}/report", Flow::V1, crate::http::limits::MAX_GROUP_BODY_BYTES => pages::report;
}
